//! Single-instance loopback IPC so Windows Explorer multi-selection right-click
//! (`BaRenamer.exe "file1"`, `BaRenamer.exe "file2"`, ...) seamlessly coalesces into one window.
//!
//! Uses pure `std::net` (zero extra crates, zero unsafe FFI, retry-resilient forwarding).

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

const IPC_ADDR: &str = "127.0.0.1:47829";

/// Result of attempting to become the primary instance.
pub enum InstanceRole {
    /// We bound the IPC port and are the primary running instance.
    Primary(TcpListener),
    /// Another instance is already running; we forwarded our paths and should exit cleanly.
    ForwardedToExisting,
}

/// Attempts to claim primary instance ownership. If another BaRenamer instance is already active,
/// forwards `startup_paths` to it over localhost (with brief retries for simultaneous Explorer
/// multi-process launches) and returns `ForwardedToExisting`.
///
/// When `wait_for_relaunch` is `true` (used immediately after an in-place auto-update), waits up
/// to ~3 seconds for the exiting previous instance to release the IPC port so the new version
/// always starts cleanly.
pub fn acquire_or_forward(startup_paths: &[PathBuf], wait_for_relaunch: bool) -> InstanceRole {
    let addr: SocketAddr = IPC_ADDR.parse().expect("valid loopback address");
    let max_attempts = if wait_for_relaunch { 30 } else { 8 };

    for attempt in 0..max_attempts {
        match TcpListener::bind(addr) {
            Ok(listener) => return InstanceRole::Primary(listener),
            Err(_) => {
                if wait_for_relaunch {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                if startup_paths.is_empty() {
                    return InstanceRole::ForwardedToExisting;
                }
                if try_forward_paths(addr, startup_paths) {
                    return InstanceRole::ForwardedToExisting;
                }
                // Brief backoff in case primary instance just bound or is initializing.
                std::thread::sleep(Duration::from_millis(35 + attempt * 15));
            }
        }
    }

    // Final fallback: attempt to bind once more in case the previous holder exited.
    match TcpListener::bind(addr) {
        Ok(listener) => InstanceRole::Primary(listener),
        Err(_) => {
            if !wait_for_relaunch {
                let _ = try_forward_paths(addr, startup_paths);
            }
            InstanceRole::ForwardedToExisting
        }
    }
}

fn try_forward_paths(addr: SocketAddr, paths: &[PathBuf]) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(400)) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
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
    let _ = std::thread::Builder::new()
        .name("barenamer-ipc".to_string())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let reader = BufReader::new(stream);
                let mut paths = Vec::new();
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        paths.push(PathBuf::from(trimmed));
                    }
                }
                if !paths.is_empty() {
                    on_paths(paths);
                }
            }
        });
}
