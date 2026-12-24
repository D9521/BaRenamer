//! Single-instance loopback IPC so Windows Explorer multi-selection right-click
//! (`BaRenamer.exe "file1"`, `BaRenamer.exe "file2"`, ...) seamlessly coalesces into one window.
//!
//! Uses pure `std::net` (zero extra crates, zero unsafe FFI, retry-resilient forwarding).

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

const IPC_PORT: u16 = 47_829;
const MAX_IPC_LINES_PER_CONN: usize = 50_000;

/// Result of attempting to become the primary instance.
pub enum InstanceRole {
    /// We bound the IPC port and are the primary running instance.
    Primary(TcpListener),
    /// Another instance is already running; we forwarded our paths and should exit cleanly.
    ForwardedToExisting,
}

/// Attempts to claim primary instance ownership. If another `BaRenamer` instance is already active,
/// forwards `startup_paths` to it over localhost (with brief retries for simultaneous Explorer
/// multi-process launches) and returns `ForwardedToExisting`.
///
/// When `wait_for_relaunch` is `true` (used immediately after an in-place auto-update), waits up
/// to ~3 seconds for the exiting previous instance to release the IPC port so the new version
/// always starts cleanly.
pub fn acquire_or_forward(startup_paths: &[PathBuf], wait_for_relaunch: bool) -> InstanceRole {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, IPC_PORT));
    let max_attempts: u64 = if wait_for_relaunch { 30 } else { 8 };

    for attempt in 0..max_attempts {
        if let Ok(listener) = TcpListener::bind(addr) {
            return InstanceRole::Primary(listener);
        }
        if wait_for_relaunch {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        if startup_paths.is_empty() || try_forward_paths(addr, startup_paths) {
            return InstanceRole::ForwardedToExisting;
        }
        // Brief backoff in case primary instance just bound or is initializing.
        std::thread::sleep(Duration::from_millis(35 + attempt * 15));
    }

    // Final fallback: attempt to bind once more in case the previous holder exited.
    if let Ok(listener) = TcpListener::bind(addr) {
        InstanceRole::Primary(listener)
    } else {
        if !wait_for_relaunch {
            let _ = try_forward_paths(addr, startup_paths);
        }
        InstanceRole::ForwardedToExisting
    }
}

fn try_forward_paths(addr: SocketAddr, paths: &[PathBuf]) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(400)) else {
        return false;
    };
    drop(stream.set_write_timeout(Some(Duration::from_millis(500))));
    for p in paths {
        if writeln!(stream, "{}", p.to_string_lossy()).is_err() {
            return false;
        }
    }
    stream.flush().is_ok()
}

/// Spawns a tiny background thread that listens for forwarded paths from Explorer context-menu
/// invocations and hands them to `on_paths`.
pub fn start_ipc_listener<F>(listener: TcpListener, on_paths: F)
where
    F: Fn(Vec<PathBuf>) + Send + 'static,
{
    let spawn_res = std::thread::Builder::new()
        .name("barenamer-ipc".to_string())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                drop(stream.set_read_timeout(Some(Duration::from_millis(500))));
                let reader = BufReader::new(stream);
                let paths: Vec<PathBuf> = reader
                    .lines()
                    .take(MAX_IPC_LINES_PER_CONN)
                    .map_while(Result::ok)
                    .filter_map(|line| {
                        let trimmed = line.trim();
                        (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
                    })
                    .collect();
                if !paths.is_empty() {
                    on_paths(paths);
                }
            }
        });
    // Non-fatal if OS rejects spawning the auxiliary IPC thread; primary UI still runs normally.
    drop(spawn_res);
}
