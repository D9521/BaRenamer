//! Bounded, deadline-enforced IPC wire protocol, token generation, and endpoint parsing.

use sha2::{Digest, Sha256};
use std::collections::hash_map::RandomState;
use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(super) const MAX_ENDPOINT_FILE_BYTES: u64 = 512;
pub(super) const MAX_AUTH_LINE_BYTES: usize = 256;
pub(super) const MAX_IPC_LINES_PER_CONN: usize = 50_000;
pub(super) const MAX_IPC_LINE_BYTES: usize = 16 * 1024;
pub(super) const MAX_IPC_BYTES_PER_CONN: u64 = 4 * 1024 * 1024;
pub(super) const IPC_IO_TIMEOUT: Duration = Duration::from_millis(300);
pub(super) const IPC_CONN_DEADLINE: Duration = Duration::from_secs(2);

/// Wraps a `Read` stream and aborts immediately once `deadline` is exceeded (prevents slowloris).
pub(super) struct DeadlineReader<R> {
    inner: R,
    deadline: Instant,
}

impl<R> DeadlineReader<R> {
    pub(super) fn new(inner: R, deadline: Instant) -> Self {
        Self { inner, deadline }
    }
}

impl<R: Read> Read for DeadlineReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if Instant::now() >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "IPC connection deadline exceeded",
            ));
        }
        self.inner.read(buf)
    }
}

pub(super) fn handle_ipc_connection<F>(stream: &TcpStream, expected_token: &str, on_paths: &F)
where
    F: Fn(Vec<PathBuf>),
{
    let deadline = Instant::now() + IPC_CONN_DEADLINE;
    drop(stream.set_read_timeout(Some(IPC_IO_TIMEOUT)));
    drop(stream.set_write_timeout(Some(IPC_IO_TIMEOUT)));

    let mut reader = BufReader::new(DeadlineReader::new(stream, deadline));
    let Ok(Some(auth_line)) = read_bounded_line(&mut reader, MAX_AUTH_LINE_BYTES) else {
        return;
    };

    let mut writer = stream;
    if let Some(tok) = auth_line.strip_prefix("PING ") {
        if constant_time_eq(tok.as_bytes(), expected_token.as_bytes()) {
            drop(writer.write_all(b"OK\n"));
            drop(writer.flush());
        }
        return;
    }

    let Some(tok) = auth_line.strip_prefix("AUTH ") else {
        return;
    };
    if !constant_time_eq(tok.as_bytes(), expected_token.as_bytes()) {
        return;
    }
    if writer.write_all(b"OK\n").is_err() || writer.flush().is_err() {
        return;
    }

    let paths = read_bounded_paths_from_buf(&mut reader, deadline, MAX_IPC_BYTES_PER_CONN);
    if !paths.is_empty() {
        on_paths(paths);
    }
}

pub(super) fn read_bounded_paths_from_buf<R: BufRead>(
    reader: &mut R,
    deadline: Instant,
    max_total_bytes: u64,
) -> Vec<PathBuf> {
    let mut limited = reader.take(max_total_bytes);
    let mut paths = Vec::new();
    while paths.len() < MAX_IPC_LINES_PER_CONN && Instant::now() < deadline {
        let Ok(Some(line)) = read_bounded_line(&mut limited, MAX_IPC_LINE_BYTES) else {
            break;
        };
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            paths.push(PathBuf::from(trimmed));
        }
    }
    paths
}

pub(super) fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    let limit = u64::try_from(max_bytes.saturating_add(1)).unwrap_or(u64::MAX);
    let read = reader.take(limit).read_until(b'\n', &mut buf)?;
    if read == 0 {
        return Ok(None);
    }
    if buf.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "IPC line exceeded byte limit",
        ));
    }
    if buf.ends_with(b"\n") {
        buf.pop();
        if buf.ends_with(b"\r") {
            buf.pop();
        }
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub(super) fn read_endpoint_raw(path: &Path) -> io::Result<String> {
    let file = File::open(path)?;
    let mut buf = Vec::with_capacity(128);
    file.take(MAX_ENDPOINT_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut buf)?;
    if u64::try_from(buf.len()).unwrap_or(u64::MAX) > MAX_ENDPOINT_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "oversized endpoint file",
        ));
    }
    String::from_utf8(buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub(super) fn parse_endpoint(raw: &str) -> Option<(u16, String)> {
    let mut lines = raw.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let token = lines.next()?.trim();
    if port == 0 || token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some((port, token.to_string()))
}

pub(super) fn remove_endpoint_if_exact(path: &Path, expected_raw: &str) {
    if read_endpoint_raw(path).is_ok_and(|cur| cur == expected_raw) {
        drop(fs::remove_file(path));
    }
}

pub(super) fn remove_endpoint_if_token_matches(path: &Path, expected_token: &str) {
    if read_endpoint_raw(path)
        .ok()
        .and_then(|raw| parse_endpoint(&raw))
        .is_some_and(|(_, tok)| constant_time_eq(tok.as_bytes(), expected_token.as_bytes()))
    {
        drop(fs::remove_file(path));
    }
}

pub(super) fn generate_session_token() -> String {
    let mut hasher = Sha256::new();
    hasher.update(std::process::id().to_le_bytes());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    hasher.update(now.as_nanos().to_le_bytes());
    // Mix four independent OS-seeded RandomState instances for 256 bits of CSPRNG entropy.
    for round in 0u64..4 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(round);
        hasher.update(h.finish().to_le_bytes());
    }
    encode_hex_lower(&hasher.finalize())
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

pub(super) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
