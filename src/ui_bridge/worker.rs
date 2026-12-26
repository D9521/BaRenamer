//! Lightweight `std::thread` + `std::sync::mpsc` background worker with configurable debouncing,
//! `AtomicU64` stale-job cancellation, race-free incremental scanning, lazy EXIF/audio caching,
//! and non-blocking batch/undo execution.

use barenamer::core::collision::{CollisionOptions, resolve_collisions_with_options};
use barenamer::core::csv_io::CsvTable;
use barenamer::core::error::CoreError;
use barenamer::core::executor::{
    BatchOperation, ExecutionReport, execute_plan_cancellable, plan_execution,
};
use barenamer::core::metadata::MetadataCache;
use barenamer::core::model::{
    BatchMode, ConflictPolicy, DirPool, FileEntry, PreviewResult, PreviewStats,
};
use barenamer::core::pipeline::{CompiledPipeline, EvalOptions, MethodNode};
use barenamer::core::scanner::{
    ScanOptions, ScannedItem, scan_paths_incremental, system_time_to_unix_secs,
};
use barenamer::core::undo::{UndoBatch, UndoBatchHeader, UndoStore};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WORKER_CHANNEL_CAPACITY: usize = 64;

/// Immutable shared snapshot of file-list inputs for background preview jobs.
/// Reused across rapid method edits via `Arc::clone` instead of deep-cloning 50k rows per keystroke.
pub struct PreviewInputSnapshot {
    pub entries: Vec<FileEntry>,
    pub dirs: DirPool,
    pub manual_overrides: HashMap<u32, String>,
}

/// Snapshot sent to the background preview engine.
pub struct PreviewJob {
    pub generation: u64,
    pub debounce_ms: u64,
    pub snapshot: Arc<PreviewInputSnapshot>,
    pub methods: Vec<MethodNode>,
    pub mode: BatchMode,
    pub target_dir: Option<PathBuf>,
    pub policy: ConflictPolicy,
    pub check_disk: bool,
    pub pair_renaming: bool,
    pub collision_options: CollisionOptions,
    pub csv_table: Option<Arc<CsvTable>>,
}

/// Commands dispatched from UI thread to the background worker.
pub enum WorkerCommand {
    /// Coalesced wake signal indicating a fresh `PreviewJob` is waiting in the latest-only slot.
    PreviewPending,
    ScanPathsIncremental {
        inputs: Vec<PathBuf>,
        options: ScanOptions,
        existing_keys: HashSet<(String, String)>,
    },
    ExecuteBatch {
        mode: BatchMode,
        operations: Vec<BatchOperation>,
        undo_store: UndoStore,
        cancel_flag: Arc<AtomicBool>,
    },
    ExecuteUndo {
        batch: UndoBatch,
        selected_indices: Vec<usize>,
        undo_store: UndoStore,
    },
    ClearCache,
    /// Releases rebuildable metadata caches while idle/minimized without cancelling pending previews.
    TrimCaches,
    /// Refreshes file size & timestamps off the UI thread and invalidates stale metadata cache.
    RefreshDisk {
        snapshot: Arc<PreviewInputSnapshot>,
    },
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
    DiskRefreshFinished {
        updates: HashMap<u32, Option<(u64, i64, i64)>>,
    },
    UndoFinished {
        report: ExecutionReport,
    },
}

type EventEmitter = Arc<dyn Fn(WorkerEvent) + Send + Sync>;

/// Handle to the single lightweight background worker thread.
pub struct BackgroundWorker {
    tx: Mutex<Option<SyncSender<WorkerCommand>>>,
    latest_preview: Arc<Mutex<Option<PreviewJob>>>,
    preview_notified: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl BackgroundWorker {
    /// Spawns the background worker thread. `emit` forwards results to the Slint UI thread.
    ///
    /// # Errors
    /// Returns `std::io::Error` if the OS refuses to spawn the worker thread.
    pub fn spawn<F>(emit: F) -> std::io::Result<Self>
    where
        F: Fn(WorkerEvent) + Send + Sync + 'static,
    {
        let (tx, rx) = mpsc::sync_channel::<WorkerCommand>(WORKER_CHANNEL_CAPACITY);
        let latest_preview = Arc::new(Mutex::new(None));
        let preview_notified = Arc::new(AtomicBool::new(false));
        let generation = Arc::new(AtomicU64::new(0));

        let slot_worker = Arc::clone(&latest_preview);
        let notified_worker = Arc::clone(&preview_notified);
        let gen_worker = Arc::clone(&generation);
        let emit: EventEmitter = Arc::new(emit);

        let handle = std::thread::Builder::new()
            .name("barenamer-worker".to_string())
            .spawn(move || {
                run_worker_loop(&rx, &slot_worker, &notified_worker, &gen_worker, &emit);
            })?;

        Ok(Self {
            tx: Mutex::new(Some(tx)),
            latest_preview,
            preview_notified,
            generation,
            handle: Mutex::new(Some(handle)),
        })
    }

    pub fn schedule_preview(&self, mut job: PreviewJob) {
        let gen_id = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        job.generation = gen_id;
        if let Ok(mut slot) = self.latest_preview.lock() {
            *slot = Some(job);
        }
        // Coalesce rapid keystrokes into at most one wake token in the bounded command channel.
        if !self.preview_notified.swap(true, Ordering::AcqRel)
            && let Ok(guard) = self.tx.lock()
            && let Some(tx) = guard.as_ref()
            && tx.try_send(WorkerCommand::PreviewPending).is_err()
        {
            self.preview_notified.store(false, Ordering::Release);
        }
    }

    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn send(&self, cmd: WorkerCommand) {
        if let Ok(guard) = self.tx.lock()
            && let Some(tx) = guard.as_ref()
        {
            // Bounded send; only disconnects after `shutdown()` drops the sender.
            drop(tx.send(cmd));
        }
    }

    /// Gracefully stops the worker thread by closing its command channel and joining it.
    pub fn shutdown(&self) {
        // Bump generation so any in-flight preview aborts immediately at its next check.
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut slot) = self.latest_preview.lock() {
            *slot = None;
        }
        if let Ok(mut tx_slot) = self.tx.lock() {
            drop(tx_slot.take());
        }
        if let Some(handle) = self.handle.lock().ok().and_then(|mut g| g.take()) {
            drop(handle.join());
        }
    }
}

impl Drop for BackgroundWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum NextWorkerAction {
    Command(WorkerCommand),
    RunPendingPreview,
    Disconnected,
}

fn recv_next_action(
    rx: &Receiver<WorkerCommand>,
    pending_preview: Option<&PreviewJob>,
) -> NextWorkerAction {
    let Some(pending) = pending_preview else {
        return match rx.recv() {
            Ok(cmd) => NextWorkerAction::Command(cmd),
            Err(_) => NextWorkerAction::Disconnected,
        };
    };
    let wait = Duration::from_millis(pending.debounce_ms.clamp(20, 400));
    match rx.recv_timeout(wait) {
        Ok(cmd) => NextWorkerAction::Command(cmd),
        Err(RecvTimeoutError::Timeout) => NextWorkerAction::RunPendingPreview,
        Err(RecvTimeoutError::Disconnected) => NextWorkerAction::Disconnected,
    }
}

fn run_worker_loop(
    rx: &Receiver<WorkerCommand>,
    latest_preview: &Mutex<Option<PreviewJob>>,
    preview_notified: &AtomicBool,
    gen_worker: &AtomicU64,
    emit: &EventEmitter,
) {
    let mut meta_cache = MetadataCache::new();
    let mut pending_preview: Option<PreviewJob> = None;

    loop {
        match recv_next_action(rx, pending_preview.as_ref()) {
            NextWorkerAction::Disconnected => break,
            NextWorkerAction::RunPendingPreview => {
                run_pending_preview(&mut pending_preview, gen_worker, &mut meta_cache, emit);
            }
            NextWorkerAction::Command(cmd) => dispatch_worker_command(
                cmd,
                latest_preview,
                preview_notified,
                &mut pending_preview,
                &mut meta_cache,
                emit,
            ),
        }
    }
}

fn run_pending_preview(
    pending_preview: &mut Option<PreviewJob>,
    gen_worker: &AtomicU64,
    meta_cache: &mut MetadataCache,
    emit: &EventEmitter,
) {
    if let Some(job) = pending_preview.take() {
        run_preview_job(&job, gen_worker, meta_cache, emit.as_ref());
    }
}

fn dispatch_worker_command(
    cmd: WorkerCommand,
    latest_preview: &Mutex<Option<PreviewJob>>,
    preview_notified: &AtomicBool,
    pending_preview: &mut Option<PreviewJob>,
    meta_cache: &mut MetadataCache,
    emit: &EventEmitter,
) {
    match cmd {
        WorkerCommand::PreviewPending => {
            preview_notified.store(false, Ordering::Release);
            if let Ok(mut slot) = latest_preview.lock()
                && let Some(job) = slot.take()
            {
                *pending_preview = Some(job);
            }
        }
        WorkerCommand::ClearCache => {
            *pending_preview = None;
            if let Ok(mut slot) = latest_preview.lock() {
                *slot = None;
            }
            meta_cache.clear_and_shrink();
        }
        WorkerCommand::TrimCaches => {
            meta_cache.clear_and_shrink();
        }
        WorkerCommand::RefreshDisk { snapshot } => {
            meta_cache.clear_and_shrink();
            let updates = collect_disk_refresh(&snapshot);
            emit(WorkerEvent::DiskRefreshFinished { updates });
        }
        WorkerCommand::ScanPathsIncremental {
            inputs,
            options,
            mut existing_keys,
        } => {
            let new_items = scan_paths_incremental(&inputs, &options, &mut existing_keys);
            emit(WorkerEvent::ScanIncrementalFinished { new_items });
        }
        WorkerCommand::ExecuteBatch {
            mode,
            operations,
            undo_store,
            cancel_flag,
        } => execute_batch_cmd(mode, operations, &undo_store, &cancel_flag, emit),
        WorkerCommand::ExecuteUndo {
            batch,
            selected_indices,
            undo_store,
        } => execute_undo_cmd(&batch, &selected_indices, &undo_store, emit),
    }
}

fn collect_disk_refresh(snapshot: &PreviewInputSnapshot) -> HashMap<u32, Option<(u64, i64, i64)>> {
    let mut updates = HashMap::with_capacity(snapshot.entries.len());
    for entry in &snapshot.entries {
        let full = entry.full_path(&snapshot.dirs);
        let refreshed = std::fs::metadata(&full).ok().map(|meta| {
            let size = if meta.is_dir() { 0 } else { meta.len() };
            let modified = meta
                .modified()
                .ok()
                .and_then(system_time_to_unix_secs)
                .unwrap_or(entry.modified_secs);
            let created = meta
                .created()
                .ok()
                .and_then(system_time_to_unix_secs)
                .unwrap_or(entry.created_secs);
            (size, modified, created)
        });
        updates.insert(entry.id, refreshed);
    }
    updates
}

fn execute_batch_cmd(
    mode: BatchMode,
    operations: Vec<BatchOperation>,
    undo_store: &UndoStore,
    cancel_flag: &AtomicBool,
    emit: &EventEmitter,
) {
    let plan = plan_execution(mode, operations);
    let mut last_tick = Instant::now();
    let report = execute_plan_cancellable(&plan, Some(cancel_flag), |done, total| {
        if done == total || last_tick.elapsed() >= Duration::from_millis(40) {
            last_tick = Instant::now();
            emit(WorkerEvent::BatchProgress { done, total });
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

fn execute_undo_cmd(
    batch: &UndoBatch,
    selected_indices: &[usize],
    undo_store: &UndoStore,
    emit: &EventEmitter,
) {
    let mut last_tick = Instant::now();
    let report = undo_store
        .execute_undo(batch, selected_indices, |done, total| {
            if done == total || last_tick.elapsed() >= Duration::from_millis(40) {
                last_tick = Instant::now();
                emit(WorkerEvent::BatchProgress { done, total });
            }
        })
        .unwrap_or_default();
    emit(WorkerEvent::UndoFinished { report });
}

fn run_preview_job(
    job: &PreviewJob,
    gen_atom: &AtomicU64,
    meta_cache: &mut MetadataCache,
    emit: &(dyn Fn(WorkerEvent) + Send + Sync),
) {
    if is_stale_generation(gen_atom, job.generation) {
        return;
    }

    let t0 = Instant::now();
    let compiled = match CompiledPipeline::compile(&job.methods) {
        Ok(p) => p,
        Err(CoreError::InvalidRegex {
            method_index,
            message,
        }) => {
            emit_regex_error_preview(job, method_index, message, t0, emit);
            return;
        }
        Err(_) => return,
    };

    let Some(mut previews) = evaluate_preview_batch(&compiled, job, gen_atom, meta_cache) else {
        return;
    };
    if is_stale_generation(gen_atom, job.generation) {
        return;
    }

    let mut stats = resolve_collisions_with_options(
        &job.snapshot.entries,
        &job.snapshot.dirs,
        &mut previews,
        job.mode,
        job.target_dir.as_deref(),
        job.policy,
        job.check_disk,
        &job.collision_options,
    );
    stats.elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

    if is_stale_generation(gen_atom, job.generation) {
        return;
    }
    emit(WorkerEvent::PreviewReady {
        generation: job.generation,
        previews,
        stats,
        regex_error: None,
    });
}

#[inline]
fn is_stale_generation(gen_atom: &AtomicU64, expected: u64) -> bool {
    gen_atom.load(Ordering::Relaxed) != expected
}

fn evaluate_preview_batch(
    compiled: &CompiledPipeline,
    job: &PreviewJob,
    gen_atom: &AtomicU64,
    meta_cache: &mut MetadataCache,
) -> Option<Vec<PreviewResult>> {
    let overrides_ref =
        (!job.snapshot.manual_overrides.is_empty()).then_some(&job.snapshot.manual_overrides);
    let dynamic_target_dir = (job.mode != BatchMode::Rename)
        .then(|| job.target_dir.as_deref().and_then(|p| p.to_str()))
        .flatten();
    let eval_opts = EvalOptions {
        cancel_gen: Some((gen_atom, job.generation)),
        pair_renaming: job.pair_renaming,
        manual_overrides: overrides_ref,
        dynamic_target_dir,
        csv_table: job.csv_table.as_deref(),
    };
    compiled.evaluate_batch_extended(
        &job.snapshot.entries,
        &job.snapshot.dirs,
        meta_cache,
        &eval_opts,
    )
}

fn emit_regex_error_preview(
    job: &PreviewJob,
    method_index: usize,
    message: String,
    t0: Instant,
    emit: &(dyn Fn(WorkerEvent) + Send + Sync),
) {
    let previews = vec![PreviewResult::default(); job.snapshot.entries.len()];
    let stats = PreviewStats {
        total: job.snapshot.entries.len(),
        enabled: job
            .snapshot
            .entries
            .iter()
            .filter(|e| e.is_enabled())
            .count(),
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        ..PreviewStats::default()
    };
    emit(WorkerEvent::PreviewReady {
        generation: job.generation,
        previews,
        stats,
        regex_error: Some((method_index, message)),
    });
}
