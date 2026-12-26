//! Authenticated per-user single-instance loopback IPC so Windows Explorer multi-selection
//! right-click (`BaRenamer.exe "file1"`, `BaRenamer.exe "file2"`, ...) coalesces into one window.
//!
//! Security & reliability properties:
//! - Dynamic OS-assigned ephemeral loopback port (zero collision with other programs or users).
//! - Per-user private endpoint file (`%LOCALAPPDATA%\BaRenamer\ipc.endpoint`) with a 256-bit
//!   per-session secret token verified before accepting or forwarding any file paths.
//! - Bounded concurrent connection workers with hard byte, line, and per-read wall-clock deadline
//!   limits (zero OOM, slowloris, or head-of-line accept blocking).
//! - Graceful RAII shutdown that wakes the accept loop, joins the listener thread, and removes
//!   the endpoint file cleanly.

mod protocol;

use barenamer::core::config::StorageLayout;
use protocol::{
    IPC_IO_TIMEOUT, generate_session_token, handle_ipc_connection, parse_endpoint,
    read_bounded_line, read_endpoint_raw, remove_endpoint_if_exact,
    remove_endpoint_if_token_matches,
};
use std::fs::{self, OpenOptions};
use std::io::{self, BufReader, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const ENDPOINT_FILE_NAME: &str = "ipc.endpoint";
const IPC_CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const MAX_CONCURRENT_IPC_CONNS: usize = 8;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Bound primary IPC server awaiting `start_ipc_listener`.
pub struct IpcServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    endpoint_path: PathBuf,
    token: String,
}

/// Result of attempting to become the primary instance.
pub enum InstanceRole {
    /// We claimed primary ownership (with `Some(server)` when IPC endpoint is active,
    /// or `None` in degraded fallback mode if the user data directory is read-only).
    Primary(Option<IpcServer>),
    /// A verified existing `BaRenamer` instance is running; paths were forwarded.
    ForwardedToExisting,
}

/// RAII handle for the running IPC accept thread; drops/shuts down cleanly on exit.
pub struct IpcListenerGuard {
    stop_flag: Arc<AtomicBool>,
    local_addr: SocketAddr,
    endpoint_path: PathBuf,
    token: String,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl IpcListenerGuard {
    /// Stops the IPC accept thread, removes the owned endpoint file, and joins the thread.
    pub fn shutdown(&self) {
        if self.stop_flag.swap(true, Ordering::AcqRel) {
            return;
        }
        remove_endpoint_if_token_matches(&self.endpoint_path, &self.token);
        // Unblock `listener.accept()` immediately without polling timeouts.
        drop(TcpStream::connect_timeout(
            &self.local_addr,
            Duration::from_millis(100),
        ));
        if let Some(handle) = self.handle.lock().ok().and_then(|mut guard| guard.take()) {
            drop(handle.join());
        }
    }
}

impl Drop for IpcListenerGuard {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct ActiveConnGuard(Arc<AtomicUsize>);

impl ActiveConnGuard {
    fn try_acquire(counter: &Arc<AtomicUsize>) -> Option<Self> {
        let mut cur = counter.load(Ordering::Relaxed);
        while cur < MAX_CONCURRENT_IPC_CONNS {
            match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return Some(Self(Arc::clone(counter))),
                Err(actual) => cur = actual,
            }
        }
        None
    }
}

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Attempts to claim primary instance ownership. If another verified `BaRenamer` instance is
/// already active for the current user, forwards `startup_paths` to it over authenticated
/// localhost IPC and returns `ForwardedToExisting`.
pub fn acquire_or_forward(startup_paths: &[PathBuf], wait_for_relaunch: bool) -> InstanceRole {
    let endpoint_path = StorageLayout::standard_data_dir_default().join(ENDPOINT_FILE_NAME);
    acquire_or_forward_at(&endpoint_path, startup_paths, wait_for_relaunch)
}

fn acquire_or_forward_at(
    endpoint_path: &Path,
    startup_paths: &[PathBuf],
    wait_for_relaunch: bool,
) -> InstanceRole {
    let max_attempts: u64 = if wait_for_relaunch { 30 } else { 10 };

    for attempt in 0..max_attempts {
        match probe_existing_endpoint(endpoint_path, startup_paths, wait_for_relaunch) {
            ProbeOutcome::Forwarded => return InstanceRole::ForwardedToExisting,
            ProbeOutcome::WaitRelaunch => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            ProbeOutcome::BusyRetry => {
                std::thread::sleep(Duration::from_millis(30 + attempt * 15));
                continue;
            }
            ProbeOutcome::Stale(Some(raw)) => remove_endpoint_if_exact(endpoint_path, &raw),
            ProbeOutcome::Stale(None) | ProbeOutcome::Missing => {}
        }

        match try_start_primary(endpoint_path) {
            ClaimOutcome::Claimed(server) => return InstanceRole::Primary(Some(server)),
            ClaimOutcome::Contended => {
                std::thread::sleep(Duration::from_millis(25 + attempt * 10));
            }
            ClaimOutcome::IoFallback => return InstanceRole::Primary(None),
        }
    }

    // Final check before falling back to Primary(None): never silently exit without verifying
    // a genuine live BaRenamer instance accepted our session token.
    if !wait_for_relaunch
        && matches!(
            probe_existing_endpoint(endpoint_path, startup_paths, false),
            ProbeOutcome::Forwarded
        )
    {
        return InstanceRole::ForwardedToExisting;
    }
    InstanceRole::Primary(None)
}

enum ProbeOutcome {
    Missing,
    Stale(Option<String>),
    BusyRetry,
    WaitRelaunch,
    Forwarded,
}

fn probe_existing_endpoint(
    endpoint_path: &Path,
    startup_paths: &[PathBuf],
    wait_for_relaunch: bool,
) -> ProbeOutcome {
    let raw = match read_endpoint_raw(endpoint_path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return ProbeOutcome::Missing,
        Err(_) => return ProbeOutcome::Stale(None),
    };
    let Some((port, token)) = parse_endpoint(&raw) else {
        return ProbeOutcome::Stale(Some(raw));
    };
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    if wait_for_relaunch {
        return match try_forward_paths(addr, &token, &[]) {
            ForwardOutcome::Ok => ProbeOutcome::WaitRelaunch,
            ForwardOutcome::Stale => ProbeOutcome::Stale(Some(raw)),
            ForwardOutcome::TransientError => ProbeOutcome::BusyRetry,
        };
    }
    match try_forward_paths(addr, &token, startup_paths) {
        ForwardOutcome::Ok => ProbeOutcome::Forwarded,
        ForwardOutcome::Stale => ProbeOutcome::Stale(Some(raw)),
        ForwardOutcome::TransientError => ProbeOutcome::BusyRetry,
    }
}

enum ClaimOutcome {
    Claimed(IpcServer),
    Contended,
    IoFallback,
}

fn try_start_primary(endpoint_path: &Path) -> ClaimOutcome {
    let Ok(listener) = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))) else {
        return ClaimOutcome::IoFallback;
    };
    let Ok(local_addr) = listener.local_addr() else {
        return ClaimOutcome::IoFallback;
    };
    let token = generate_session_token();
    let payload = format!("{}\n{token}\n", local_addr.port());
    match write_endpoint_exclusively(endpoint_path, &payload) {
        Ok(()) => ClaimOutcome::Claimed(IpcServer {
            listener,
            local_addr,
            endpoint_path: endpoint_path.to_path_buf(),
            token,
        }),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => ClaimOutcome::Contended,
        Err(_) => ClaimOutcome::IoFallback,
    }
}

fn write_endpoint_exclusively(endpoint_path: &Path, payload: &str) -> io::Result<()> {
    let Some(parent) = endpoint_path.parent() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "endpoint path has no parent directory",
        ));
    };
    if !parent.as_os_str().is_empty() {
        fs::create_dir_all(parent)?;
    }

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".ipc.{}.{seq}.tmp", std::process::id()));
    let mut tmp = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;
    if let Err(e) = tmp.write_all(payload.as_bytes()).and_then(|()| tmp.flush()) {
        drop(tmp);
        drop(fs::remove_file(&tmp_path));
        return Err(e);
    }
    drop(tmp);

    let link_res = fs::hard_link(&tmp_path, endpoint_path);
    drop(fs::remove_file(&tmp_path));
    match link_res {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::Unsupported => {
            // Fallback for filesystems without hard links (e.g. FAT32 removable media).
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(endpoint_path)?;
            file.write_all(payload.as_bytes())?;
            file.flush()
        }
        Err(e) => Err(e),
    }
}

enum ForwardOutcome {
    Ok,
    Stale,
    TransientError,
}

fn try_forward_paths(addr: SocketAddr, token: &str, paths: &[PathBuf]) -> ForwardOutcome {
    let mut stream = match TcpStream::connect_timeout(&addr, IPC_CONNECT_TIMEOUT) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => return ForwardOutcome::Stale,
        Err(_) => return ForwardOutcome::TransientError,
    };
    drop(stream.set_write_timeout(Some(IPC_IO_TIMEOUT)));
    drop(stream.set_read_timeout(Some(IPC_IO_TIMEOUT)));

    let header = if paths.is_empty() {
        format!("PING {token}\n")
    } else {
        format!("AUTH {token}\n")
    };
    if stream.write_all(header.as_bytes()).is_err() || stream.flush().is_err() {
        return ForwardOutcome::Stale;
    }

    let mut reader = BufReader::new(&stream);
    let Ok(Some(ack)) = read_bounded_line(&mut reader, 32) else {
        return ForwardOutcome::Stale;
    };
    if ack != "OK" {
        return ForwardOutcome::Stale;
    }
    if paths.is_empty() {
        return ForwardOutcome::Ok;
    }

    for path in paths {
        let line = path.to_string_lossy();
        if line.contains(['\r', '\n']) {
            continue;
        }
        if writeln!(stream, "{line}").is_err() {
            return ForwardOutcome::TransientError;
        }
    }
    if stream.flush().is_err() {
        return ForwardOutcome::TransientError;
    }
    drop(stream.shutdown(Shutdown::Write));
    ForwardOutcome::Ok
}

/// Spawns the authenticated IPC background listener and returns an RAII guard for graceful shutdown.
pub fn start_ipc_listener<F>(server: IpcServer, on_paths: F) -> IpcListenerGuard
where
    F: Fn(Vec<PathBuf>) + Send + Sync + 'static,
{
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_worker = Arc::clone(&stop_flag);
    let expected_token: Arc<str> = Arc::from(server.token.as_str());
    let on_paths = Arc::new(on_paths);
    let active_conns = Arc::new(AtomicUsize::new(0));
    let listener = server.listener;

    let handle = std::thread::Builder::new()
        .name("barenamer-ipc".to_string())
        .spawn(move || {
            for incoming in listener.incoming() {
                if stop_worker.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = incoming else {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                };
                dispatch_ipc_stream(stream, &expected_token, &on_paths, &active_conns);
            }
        })
        .ok();

    IpcListenerGuard {
        stop_flag,
        local_addr: server.local_addr,
        endpoint_path: server.endpoint_path,
        token: server.token,
        handle: Mutex::new(handle),
    }
}

fn dispatch_ipc_stream<F>(
    stream: TcpStream,
    expected_token: &Arc<str>,
    on_paths: &Arc<F>,
    active_conns: &Arc<AtomicUsize>,
) where
    F: Fn(Vec<PathBuf>) + Send + Sync + 'static,
{
    let Some(conn_guard) = ActiveConnGuard::try_acquire(active_conns) else {
        return;
    };
    let tok = Arc::clone(expected_token);
    let cb = Arc::clone(on_paths);
    if std::thread::Builder::new()
        .name("barenamer-ipc-conn".to_string())
        .spawn(move || {
            let _guard = conn_guard;
            handle_ipc_connection(&stream, &tok, cb.as_ref());
        })
        .is_err()
    {
        // Thread spawn failure drops `conn_guard` and closes `stream` cleanly.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{DeadlineReader, MAX_IPC_LINE_BYTES, read_bounded_paths_from_buf};
    use std::io::Cursor;
    use std::time::Instant;

    #[test]
    fn test_ipc_authenticated_forward_and_reject_bad_token() {
        let dir = std::env::temp_dir().join(format!(
            "barenamer_ipc_test_{}_{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let endpoint = dir.join(ENDPOINT_FILE_NAME);
        let received = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let recv_clone = Arc::clone(&received);

        let role = acquire_or_forward_at(&endpoint, &[], false);
        let InstanceRole::Primary(Some(server)) = role else {
            panic!("expected primary server");
        };
        let addr = server.local_addr;
        let guard = start_ipc_listener(server, move |paths| {
            if let Ok(mut g) = recv_clone.lock() {
                g.extend(paths);
            }
        });

        // Unauthenticated client with wrong token must be rejected.
        let fake_tok = "0".repeat(64);
        assert!(matches!(
            try_forward_paths(addr, &fake_tok, &[PathBuf::from("evil.txt")]),
            ForwardOutcome::Stale
        ));

        // Authenticated second instance must forward its paths and receive ForwardedToExisting.
        let role2 = acquire_or_forward_at(&endpoint, &[PathBuf::from("good.txt")], false);
        assert!(matches!(role2, InstanceRole::ForwardedToExisting));

        for _ in 0..20 {
            if received.lock().is_ok_and(|g| !g.is_empty()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        guard.shutdown();
        assert!(!endpoint.exists(), "shutdown must remove endpoint file");
        let got = received.lock().unwrap();
        assert_eq!(*got, vec![PathBuf::from("good.txt")]);
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn test_ipc_bounded_reader_rejects_oversized_line_total_bytes_and_expired_deadline() {
        let huge_line = "a".repeat(MAX_IPC_LINE_BYTES + 1024);
        let mut cursor = Cursor::new(huge_line.into_bytes());
        assert!(read_bounded_line(&mut cursor, MAX_IPC_LINE_BYTES).is_err());

        let payload = "path_one.txt\npath_two.txt\npath_three.txt\n";
        let mut buf_reader = BufReader::new(Cursor::new(payload.as_bytes()));
        let got = read_bounded_paths_from_buf(
            &mut buf_reader,
            Instant::now() + Duration::from_secs(2),
            20,
        );
        assert!(got.len() <= 2);
        assert_eq!(got.first(), Some(&PathBuf::from("path_one.txt")));

        // Expired deadline must immediately fail `read_bounded_line` with TimedOut (no slowloris).
        let expired = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        let mut slow_reader = BufReader::new(DeadlineReader::new(Cursor::new(b"partial"), expired));
        let err = read_bounded_line(&mut slow_reader, 128).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn test_ipc_stale_foreign_port_does_not_block_startup() {
        let dir = std::env::temp_dir().join(format!(
            "barenamer_ipc_stale_{}_{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let endpoint = dir.join(ENDPOINT_FILE_NAME);

        let foreign = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let foreign_port = foreign.local_addr().unwrap().port();
        let foreign_thread = std::thread::spawn(move || {
            if let Ok((mut s, _)) = foreign.accept() {
                drop(s.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n"));
            }
        });
        fs::write(&endpoint, format!("{foreign_port}\n{}\n", "a".repeat(64))).unwrap();

        let role = acquire_or_forward_at(&endpoint, &[], false);
        let InstanceRole::Primary(Some(server)) = role else {
            panic!("must recover from foreign port collision instead of silently exiting");
        };
        let guard = start_ipc_listener(server, |_| {});
        guard.shutdown();
        drop(foreign_thread.join());
        drop(fs::remove_dir_all(&dir));
    }
}
