//! Internal shared utilities for the `core` crate.
//!
//! Keeps small cross-module primitives (hashing, PRNG, path normalization,
//! fast ASCII case folding, and best-effort cleanup) in a single place without
//! widening the public API surface.

use crate::core::collision::{normalize_dir_key, normalize_name_key};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Reusable chunk size (64 KiB) for streaming SHA-256 computation.
pub(crate) const SHA256_BUF_SIZE: usize = 64 * 1024;

/// Single step of the `SplitMix64` mixing function.
#[inline]
pub(crate) fn splitmix64(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Derives a 64-bit time-based entropy seed mixed with `xor_mix`.
#[inline]
pub(crate) fn time_entropy_u64(fallback: u64, xor_mix: u64) -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(fallback, |d| {
            u64::try_from(d.as_nanos() & u128::from(u64::MAX)).unwrap_or(fallback)
        });
    nanos ^ xor_mix
}

/// ASCII fast-path lowercase conversion (avoids Unicode table scanning on ASCII strings).
#[inline]
pub(crate) fn to_lowercase_fast(s: &str) -> String {
    if s.is_ascii() {
        s.to_ascii_lowercase()
    } else {
        s.to_lowercase()
    }
}

/// Normalizes a filesystem path into a case-insensitive `(dir_key, name_key)` lookup tuple.
#[must_use]
pub(crate) fn normalized_path_key(path: &Path) -> (String, String) {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let name = path.file_name().map_or_default(|s| s.to_string_lossy());
    (normalize_dir_key(parent), normalize_name_key(&name))
}

/// Appends `src` converted to Title Case into `out` (alphanumeric word boundaries).
pub(crate) fn push_title_case(src: &str, out: &mut String) {
    let mut at_word_start = true;
    for ch in src.chars() {
        if !ch.is_alphanumeric() {
            out.push(ch);
            at_word_start = true;
        } else if at_word_start {
            out.extend(ch.to_uppercase());
            at_word_start = false;
        } else {
            out.extend(ch.to_lowercase());
        }
    }
}

/// Streams a file into a SHA-256 hasher using caller-supplied `buf` and returns lowercase 64-char hex.
pub(crate) fn compute_file_sha256_hex_with_buf(path: &Path, buf: &mut [u8]) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    loop {
        let n = file.read(buf)?;
        if n == 0 {
            break;
        }
        if let Some(chunk) = buf.get(..n) {
            hasher.update(chunk);
        }
    }
    Ok(encode_hex_lower(&hasher.finalize()))
}

/// Encodes raw bytes into a lowercase hexadecimal string without `fmt` overhead.
pub(crate) fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0F)]));
    }
    out
}

/// Attempts to delete a temporary or rollback file; ignores `NotFound` and best-effort errors.
pub(crate) fn remove_file_best_effort(path: &Path) {
    if let Err(err) = std::fs::remove_file(path)
        && err.kind() != io::ErrorKind::NotFound
    {
        // Best-effort cleanup of temp/rollback files; failures are non-fatal.
    }
}
