//! Automated real-window memory & preview-latency audit (`--audit-mem <report_path>`).

use crate::AppWindow;
use crate::app::state::AppState;
use crate::ui_bridge::table_model::apply_stats_to_window;
use crate::ui_bridge::worker::WorkerCommand;
use barenamer::core::collision::{CollisionOptions, resolve_collisions_with_options};
use barenamer::core::metadata::MetadataCache;
use barenamer::core::model::{ApplyTo, BatchMode, ConflictPolicy, DirPool, FileEntry};
use barenamer::core::pipeline::{
    CaseMode, CompiledPipeline, MethodNode, RenameMethod, ReplaceOccurrence,
};
use slint::{ComponentHandle, Timer, TimerMode};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Measures idle private commit bytes, 10k load + preview, 50k load + preview, and post-clear
/// memory drop, writing exact metrics to `report_path` and closing cleanly.
pub fn schedule_memory_audit(
    app: &AppWindow,
    state: Rc<RefCell<AppState>>,
    report_path: PathBuf,
) -> Rc<Timer> {
    let timer = Rc::new(Timer::default());
    let timer_cb = Rc::clone(&timer);
    let weak = app.as_weak();
    let audit_step = Rc::new(RefCell::new(0u8));
    let log = Rc::new(RefCell::new(Vec::<String>::new()));

    timer.start(TimerMode::Repeated, Duration::from_millis(600), move || {
        let Some(window) = weak.upgrade() else { return };
        let mut st_num = audit_step.borrow_mut();
        match *st_num {
            0 => {
                let mb = current_private_commit_mb();
                log.borrow_mut().push(format!("idle_private_mb={mb:.2}"));
                *st_num = 1;
            }
            1 => {
                let elapsed = load_simulated_batch(&window, &state, 10_000);
                let mb = current_private_commit_mb();
                log.borrow_mut()
                    .push(format!("load_10k_private_mb={mb:.2}"));
                log.borrow_mut()
                    .push(format!("preview_10k_ms={elapsed:.2}"));
                *st_num = 2;
            }
            2 => {
                let elapsed = load_simulated_batch(&window, &state, 50_000);
                let mb = current_private_commit_mb();
                log.borrow_mut()
                    .push(format!("load_50k_private_mb={mb:.2}"));
                log.borrow_mut()
                    .push(format!("preview_50k_ms={elapsed:.2}"));
                *st_num = 3;
            }
            3 => {
                let s = state.borrow();
                s.store.borrow_mut().clear_and_shrink();
                s.table_model.notify_reset();
                s.worker.send(WorkerCommand::ClearCache);
                apply_stats_to_window(&window, 0, 0, 0, 0, 0.0, false);
                *st_num = 4;
            }
            _ => {
                timer_cb.stop();
                let mb = current_private_commit_mb();
                log.borrow_mut()
                    .push(format!("after_clear_private_mb={mb:.2}"));
                drop(std::fs::write(&report_path, log.borrow().join("\n")));
                drop(slint::quit_event_loop());
            }
        }
    });
    timer
}

fn load_simulated_batch(window: &AppWindow, state: &Rc<RefCell<AppState>>, count: usize) -> f64 {
    let (dirs, entries) = build_simulated_entries(count);
    let methods = sample_audit_methods();
    let mut cache = MetadataCache::new();
    let t0 = Instant::now();
    let Ok(compiled) = CompiledPipeline::compile(&methods) else {
        return 0.0;
    };
    let Some(mut previews) = compiled.evaluate_batch(&entries, &dirs, &mut cache, None) else {
        return 0.0;
    };
    let collision_stats = resolve_collisions_with_options(
        &entries,
        &dirs,
        &mut previews,
        BatchMode::Rename,
        None,
        ConflictPolicy::Fail,
        false,
        &CollisionOptions::default(),
    );
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let visible = {
        let mut s = state.borrow_mut();
        s.config.live_disk_check = false;
        s.methods = methods;
        s.sync_methods_to_ui();
        let vis = {
            let mut store = s.store.borrow_mut();
            store.dirs = dirs;
            store.entries = entries;
            store.previews = previews;
            store.invalidate_snapshot();
            store.rebuild_view_indices();
            store.visible_indices.len()
        };
        s.table_model.notify_reset();
        vis
    };
    apply_stats_to_window(
        window,
        collision_stats.total,
        visible,
        collision_stats.changed,
        collision_stats.conflicts + collision_stats.errors,
        elapsed_ms,
        true,
    );
    elapsed_ms
}

fn build_simulated_entries(count: usize) -> (DirPool, Vec<FileEntry>) {
    let mut dirs = DirPool::new();
    let dir_ids: Vec<u32> = (0..50)
        .map(|d| dirs.intern(&PathBuf::from(format!(r"D:\Media\Batch_{d:03}"))))
        .collect();
    let entries: Vec<FileEntry> = (0..count)
        .map(|i| {
            let dir_id = dir_ids.get(i % 50).copied().unwrap_or(0);
            FileEntry::new(
                u32::try_from(i).unwrap_or(u32::MAX),
                dir_id,
                format!("DSC_{i:06}_Vacation_Photo.JPG"),
                false,
                2_500_000,
                1_721_395_200,
                1_704_153_600,
            )
        })
        .collect();
    (dirs, entries)
}

fn sample_audit_methods() -> Vec<MethodNode> {
    vec![
        MethodNode::new(
            1,
            RenameMethod::Replace {
                find: "Vacation_Photo".into(),
                replace_with: "TaiwanTrip".into(),
                is_regex: false,
                is_wildcard: false,
                case_sensitive: true,
                occurrence: ReplaceOccurrence::All,
                apply_to: ApplyTo::Name,
            },
        ),
        MethodNode::new(
            2,
            RenameMethod::Add {
                text: "<Inc Nr:1:1:5>_".into(),
                position: 0,
                backwards: false,
                apply_to: ApplyTo::Name,
            },
        ),
        MethodNode::new(
            3,
            RenameMethod::NewCase {
                mode: CaseMode::Lower,
                apply_to: ApplyTo::Extension,
            },
        ),
    ]
}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "Windows K32GetProcessMemoryInfo FFI for memory audit"
)]
fn current_private_commit_mb() -> f64 {
    #[repr(C)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut core::ffi::c_void,
            ppsmem_counters: *mut ProcessMemoryCountersEx,
            cb: u32,
        ) -> i32;
    }

    let mut counters = ProcessMemoryCountersEx {
        cb: u32::try_from(size_of::<ProcessMemoryCountersEx>()).unwrap_or(0),
        page_fault_count: 0,
        peak_working_set_size: 0,
        working_set_size: 0,
        quota_peak_paged_pool_usage: 0,
        quota_paged_pool_usage: 0,
        quota_peak_non_paged_pool_usage: 0,
        quota_non_paged_pool_usage: 0,
        pagefile_usage: 0,
        peak_pagefile_usage: 0,
        private_usage: 0,
    };

    // SAFETY: `GetCurrentProcess()` returns a valid pseudo-handle and `counters` is properly sized.
    let ok =
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut counters, counters.cb) };
    if ok != 0 {
        #[expect(
            clippy::cast_precision_loss,
            reason = "MB memory reporting tolerates f64 precision above 2^53 bytes"
        )]
        let mb = counters.private_usage as f64 / (1024.0 * 1024.0);
        mb
    } else {
        0.0
    }
}

#[cfg(not(windows))]
fn current_private_commit_mb() -> f64 {
    0.0
}
