//! Lightweight `std::thread` + `std::sync::mpsc` background worker with configurable debouncing,
//! `AtomicU64` stale-job cancellation, race-free incremental scanning, lazy EXIF/audio caching,
//! and non-blocking batch/undo execution.

use barenamer::core::collision::{CollisionOptions, resolve_collisions_with_options};
use barenamer::core::error::CoreError;
use barenamer::core::executor::{BatchOperation, ExecutionReport, execute_plan, plan_execution};
use barenamer::core::metadata::MetadataCache;
use barenamer::core::model::{
    BatchMode, ConflictPolicy, DirPool, FileEntry, PreviewResult, PreviewStats,
};
use barenamer::core::pipeline::{CompiledPipeline, MethodNode};
use barenamer::core::scanner::{ScanOptions, ScannedItem, scan_paths_incremental};
use barenamer::core::undo::{UndoBatch, UndoBatchHeader, UndoStore};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// Snapshot sent to the background preview engine.
pub struct PreviewJob {
    pub generation: u64,
    pub debounce_ms: u64,
    pub entries: Vec<FileEntry>,
    pub dirs: DirPool,
    pub methods: Vec<MethodNode>,
    pub mode: BatchMode,
    pub target_dir: Option<PathBuf>,
    pub policy: ConflictPolicy,
    pub check_disk: bool,
    pub pair_renaming: bool,
    pub collision_options: CollisionOptions,
    pub manual_overrides: HashMap<u32, String>,
}

/// Commands dispatched from UI thread to the background worker.
pub enum WorkerCommand {
    RecomputePreview(PreviewJob),
    ScanPathsIncremental {
        inputs: Vec<PathBuf>,
        options: ScanOptions,
        existing_keys: HashSet<(String, String)>,
    },
    ExecuteBatch {
        mode: BatchMode,
        operations: Vec<BatchOperation>,
        undo_store: UndoStore,
    },
    ExecuteUndo {
        batch: UndoBatch,
        selected_indices: Vec<usize>,
        undo_store: UndoStore,
    },
    ClearCache,
}

/// Events posted back to the Slint event loop via `invoke_from_event_loop`.
pub enum WorkerEvent {
    PreviewReady {
        generation: u64,
        previews: Vec<PreviewResult>,
        stats: PreviewStats,
        regex_error: Option<(usize, String)>,
    },
    ScanIncrementalFinished {
        new_items: Vec<ScannedItem>,
    },
    BatchProgress {
        done: usize,
        total: usize,
    },
    BatchFinished {
        mode: BatchMode,
        report: ExecutionReport,
        recorded_batch: Option<UndoBatchHeader>,
    },
    UndoFinished {
        report: ExecutionReport,
    },
}

/// Handle to the single lightweight background worker thread.
pub struct BackgroundWorker {
    tx: Sender<WorkerCommand>,
    generation: Arc<AtomicU64>,
}

impl BackgroundWorker {
    /// Spawns the background worker thread. `emit` forwards results to the Slint UI thread.
    pub fn spawn<F>(emit: F) -> Self
    where
        F: Fn(WorkerEvent) + Send + Sync + 'static,
    {
        let (tx, rx) = mpsc::channel::<WorkerCommand>();
        let generation = Arc::new(AtomicU64::new(0));
        let gen_worker = Arc::clone(&generation);
        let emit = Arc::new(emit);

        std::thread::Builder::new()
            .name("barenamer-worker".to_string())
            .spawn(move || {
                let mut meta_cache = MetadataCache::new();
                let mut pending_preview: Option<PreviewJob> = None;

                loop {
                    let msg = if let Some(ref p) = pending_preview {
                        let wait = Duration::from_millis(p.debounce_ms.clamp(20, 400));
                        match rx.recv_timeout(wait) {
                            Ok(cmd) => Some(cmd),
                            Err(RecvTimeoutError::Timeout) => {
                                if let Some(job) = pending_preview.take() {
                                    run_preview_job(job, &gen_worker, &mut meta_cache, &*emit);
                                }
                                continue;
                            }
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                    } else {
                        match rx.recv() {
                            Ok(cmd) => Some(cmd),
                            Err(_) => break,
                        }
                    };

                    let Some(cmd) = msg else { continue };
                    match cmd {
                        WorkerCommand::RecomputePreview(job) => {
                            pending_preview = Some(job);
                        }
                        WorkerCommand::ClearCache => {
                            pending_preview = None;
                            meta_cache.clear_and_shrink();
                        }
                        WorkerCommand::ScanPathsIncremental {
                            inputs,
                            options,
                            mut existing_keys,
                        } => {
                            let new_items =
                                scan_paths_incremental(&inputs, &options, &mut existing_keys);
                            emit(WorkerEvent::ScanIncrementalFinished { new_items });
                        }
                        WorkerCommand::ExecuteBatch {
                            mode,
                            operations,
                            undo_store,
                        } => {
                            let plan = plan_execution(mode, operations);
                            let emit_prog = Arc::clone(&emit);
                            let mut last_tick = Instant::now();
                            let report = execute_plan(&plan, |done, total| {
                                if done == total || last_tick.elapsed() >= Duration::from_millis(40)
                                {
                                    last_tick = Instant::now();
                                    emit_prog(WorkerEvent::BatchProgress { done, total });
                                }
                            });
                            let recorded_batch = undo_store
                                .record_batch(mode, &report.succeeded)
                                .ok()
                                .flatten();
                            emit(WorkerEvent::BatchFinished {
                                mode,
                                report,
                                recorded_batch,
                            });
                        }
                        WorkerCommand::ExecuteUndo {
                            batch,
                            selected_indices,
                            undo_store,
                        } => {
                            let emit_prog = Arc::clone(&emit);
                            let mut last_tick = Instant::now();
                            let report = undo_store
                                .execute_undo(&batch, &selected_indices, |done, total| {
                                    if done == total
                                        || last_tick.elapsed() >= Duration::from_millis(40)
                                    {
                                        last_tick = Instant::now();
                                        emit_prog(WorkerEvent::BatchProgress { done, total });
                                    }
                                })
                                .unwrap_or_default();
                            emit(WorkerEvent::UndoFinished { report });
                        }
                    }
                }
            })
            .expect("spawn barenamer background worker");

        Self { tx, generation }
    }

    pub fn schedule_preview(&self, mut job: PreviewJob) -> u64 {
        let gen_id = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        job.generation = gen_id;
        let _ = self.tx.send(WorkerCommand::RecomputePreview(job));
        gen_id
    }

    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn send(&self, cmd: WorkerCommand) {
        let _ = self.tx.send(cmd);
    }
}

fn run_preview_job(
    job: PreviewJob,
    gen_atom: &AtomicU64,
    meta_cache: &mut MetadataCache,
    emit: &(dyn Fn(WorkerEvent) + Send + Sync),
) {
    if gen_atom.load(Ordering::Relaxed) != job.generation {
        return;
    }

    let t0 = Instant::now();
    let compiled = match CompiledPipeline::compile(&job.methods) {
        Ok(p) => p,
        Err(CoreError::InvalidRegex {
            method_index,
            message,
        }) => {
            let previews = vec![PreviewResult::default(); job.entries.len()];
            let stats = PreviewStats {
                total: job.entries.len(),
                enabled: job.entries.iter().filter(|e| e.is_enabled()).count(),
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                ..PreviewStats::default()
            };
            emit(WorkerEvent::PreviewReady {
                generation: job.generation,
                previews,
                stats,
                regex_error: Some((method_index, message)),
            });
            return;
        }
        Err(_) => return,
    };

    let overrides_ref = if job.manual_overrides.is_empty() {
        None
    } else {
        Some(&job.manual_overrides)
    };
    let Some(mut previews) = compiled.evaluate_batch_full(
        &job.entries,
        &job.dirs,
        meta_cache,
        Some((gen_atom, job.generation)),
        job.pair_renaming,
        overrides_ref,
    ) else {
        return;
    };

    if gen_atom.load(Ordering::Relaxed) != job.generation {
        return;
    }

    let mut stats = resolve_collisions_with_options(
        &job.entries,
        &job.dirs,
        &mut previews,
        job.mode,
        job.target_dir.as_deref(),
        job.policy,
        job.check_disk,
        &job.collision_options,
    );
    stats.elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

    if gen_atom.load(Ordering::Relaxed) != job.generation {
        return;
    }

    emit(WorkerEvent::PreviewReady {
        generation: job.generation,
        previews,
        stats,
        regex_error: None,
    });
}
