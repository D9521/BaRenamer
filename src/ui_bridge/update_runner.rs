//! Non-blocking background threads for GitHub update checks and verified EXE downloads.

use barenamer::core::updater::{
    ReleaseInfo, UpdateCheckResult, check_latest_release, download_and_verify_release,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// Events posted back to the Slint UI thread from update background tasks.
pub enum UpdateEvent {
    CheckCompleted {
        manual: bool,
        result: Result<UpdateCheckResult, String>,
    },
    DownloadProgress {
        downloaded: u64,
        total: u64,
    },
    DownloadVerified {
        new_version: String,
        staged_path: PathBuf,
    },
    DownloadFailed {
        message: String,
    },
}

/// Spawns a one-shot background thread to query GitHub Releases without blocking UI/preview.
pub fn spawn_update_check<F>(manual: bool, emit: F)
where
    F: FnOnce(UpdateEvent) + Send + 'static,
{
    let emit = std::sync::Mutex::new(Some(emit));
    let spawned = std::thread::Builder::new()
        .name("barenamer-update-check".to_string())
        .spawn({
            let emit = emit.into_inner().ok().flatten();
            move || {
                if let Some(emit) = emit {
                    let result = check_latest_release();
                    emit(UpdateEvent::CheckCompleted { manual, result });
                }
            }
        });
    // If thread spawn fails, background check is simply skipped.
    drop(spawned);
}

/// Spawns a background download + SHA-256 verification thread, emitting throttled progress updates.
pub fn spawn_update_download<F>(
    info: ReleaseInfo,
    current_exe: PathBuf,
    cancel: Arc<AtomicBool>,
    emit: F,
) where
    F: Fn(UpdateEvent) + Send + Sync + 'static,
{
    let emit = Arc::new(emit);
    let emit_worker = Arc::clone(&emit);
    let spawned = std::thread::Builder::new()
        .name("barenamer-update-dl".to_string())
        .spawn(move || {
            let mut last_tick = Instant::now();
            let res = download_and_verify_release(&info, &current_exe, &cancel, |done, total| {
                if done == total || last_tick.elapsed() >= Duration::from_millis(60) {
                    last_tick = Instant::now();
                    emit_worker(UpdateEvent::DownloadProgress {
                        downloaded: done,
                        total,
                    });
                }
            });
            match res {
                Ok(staged_path) => emit_worker(UpdateEvent::DownloadVerified {
                    new_version: info.tag_name,
                    staged_path,
                }),
                Err(message) => emit_worker(UpdateEvent::DownloadFailed { message }),
            }
        });

    if let Err(err) = spawned {
        emit(UpdateEvent::DownloadFailed {
            message: format!("無法啟動背景下載執行緒：{err}"),
        });
    }
}
