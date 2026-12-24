//! Lightweight GitHub Releases auto-updater using native Windows `WinHTTP`
//! (respects Windows system proxy/VPN, zero extra TLS crates), SHA-256 verification,
//! and atomic rename-swap self-replacement for both Standard and Portable installs.

use crate::core::error::CoreError;
use crate::core::tags::append_fmt;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Current application version from `Cargo.toml`.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// GitHub repository `owner/repo` checked for updates.
pub const GITHUB_REPO: &str = "D9521/BaRenamer";

/// Latest release API endpoint.
pub const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/D9521/BaRenamer/releases/latest";

/// Trusted HTTPS hosts permitted for update metadata & binary downloads.
const ALLOWED_HOSTS: &[&str] = &[
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

/// Simple Semantic Version (`major.minor.patch`) for reliable release comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl SemVer {
    /// Parses `"v0.3.0"` or `"0.3.0"` (ignoring optional `-prerelease`/`+build` suffix).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().trim_start_matches(['v', 'V']);
        let core = trimmed.split(['-', '+']).next()?;
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next().unwrap_or("0").parse().ok()?;
        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

/// Parsed metadata for an available GitHub Release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: SemVer,
    pub html_url: String,
    pub notes: String,
    pub exe_asset_name: String,
    pub exe_download_url: String,
    pub exe_size: u64,
    pub sha256sums_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhReleasePayload {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAssetPayload>,
}

#[derive(Debug, Deserialize)]
struct GhAssetPayload {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Result of checking GitHub Releases against `current_version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckResult {
    UpToDate { current: String },
    Available(ReleaseInfo),
}

/// Parses a GitHub `/releases/latest` JSON payload and compares it to `current_version`.
///
/// # Errors
/// Returns a user-facing error message if JSON parsing, version parsing, asset selection,
/// or HTTPS GitHub URL validation fails.
pub fn parse_github_release_json(
    json: &str,
    current_version: &str,
) -> Result<UpdateCheckResult, String> {
    let payload: GhReleasePayload =
        serde_json::from_str(json).map_err(|e| format!("解析更新資訊失敗：{e}"))?;

    if payload.draft || payload.prerelease {
        return Ok(UpdateCheckResult::UpToDate {
            current: current_version.to_string(),
        });
    }

    let remote_ver = SemVer::parse(&payload.tag_name)
        .ok_or_else(|| format!("無法識別遠端版本號：{}", payload.tag_name))?;
    let local_ver = SemVer::parse(current_version)
        .ok_or_else(|| format!("無法識別目前版本號：{current_version}"))?;

    if remote_ver <= local_ver {
        return Ok(UpdateCheckResult::UpToDate {
            current: current_version.to_string(),
        });
    }

    validate_https_github_url(&payload.html_url)?;

    let exe_asset = payload
        .assets
        .iter()
        .find(|a| {
            let lower = a.name.to_ascii_lowercase();
            Path::new(&lower)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
                && lower.contains("barenamer")
        })
        .ok_or_else(|| format!("版本 {} 尚未包含 Windows .exe 安裝檔", payload.tag_name))?;

    validate_https_github_url(&exe_asset.browser_download_url)?;

    let sha_url = payload
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .map(|a| a.browser_download_url.clone());

    if let Some(ref u) = sha_url {
        validate_https_github_url(u)?;
    }

    let notes = payload.body.unwrap_or_default().trim().to_string();

    Ok(UpdateCheckResult::Available(ReleaseInfo {
        tag_name: payload.tag_name,
        version: remote_ver,
        html_url: payload.html_url,
        notes,
        exe_asset_name: exe_asset.name.clone(),
        exe_download_url: exe_asset.browser_download_url.clone(),
        exe_size: exe_asset.size,
        sha256sums_url: sha_url,
    }))
}

/// Validates that `url` uses HTTPS and points to a trusted GitHub host.
///
/// # Errors
/// Returns an error message if `url` is not HTTPS, has an invalid port, or uses an untrusted host.
pub fn validate_https_github_url(url: &str) -> Result<(&str, u16, &str), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "更新網址必須使用 HTTPS 安全連線".to_string())?;
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => rest.split_at(idx),
        None => (rest, "/"),
    };
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (
            h,
            p.parse::<u16>()
                .map_err(|_| "更新網址埠號無效".to_string())?,
        ),
        None => (authority, 443),
    };
    let host_allowed = ALLOWED_HOSTS
        .iter()
        .any(|allowed| host.eq_ignore_ascii_case(allowed));
    if !host_allowed {
        return Err(format!("拒絕從非 GitHub 網域下載更新：{host}"));
    }
    Ok((host, port, path_and_query))
}

/// Parses a `SHA256SUMS.txt` file and extracts the lowercase hex digest for `asset_name`.
#[must_use]
pub fn parse_sha256_for_asset(sums_text: &str, asset_name: &str) -> Option<String> {
    for raw_line in sums_text.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(hash), Some(raw_name)) = (parts.next(), parts.next()) else {
            continue;
        };
        let name = raw_name.trim_start_matches('*');
        if hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && name.eq_ignore_ascii_case(asset_name)
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Computes the lowercase SHA-256 hex digest of a local file.
///
/// # Errors
/// Returns `CoreError::Io` if opening or reading `path` fails.
pub fn compute_file_sha256(path: &Path) -> Result<String, CoreError> {
    let file = File::open(path).map_err(|e| CoreError::io(path, e))?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 32 * 1024].into_boxed_slice();
    loop {
        let n = reader.read(&mut buf).map_err(|e| CoreError::io(path, e))?;
        if n == 0 {
            break;
        }
        if let Some(chunk) = buf.get(..n) {
            hasher.update(chunk);
        }
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        append_fmt(&mut hex, format_args!("{b:02x}"));
    }
    Ok(hex)
}

/// Returns the `.old` backup path beside `current_exe` (e.g. `BaRenamer.exe.old`).
#[must_use]
pub fn backup_exe_path(current_exe: &Path) -> PathBuf {
    let mut os = current_exe.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}

/// Returns the temporary download staging path beside `current_exe` (`BaRenamer.exe.new`).
#[must_use]
pub fn staging_exe_path(current_exe: &Path) -> PathBuf {
    let mut os = current_exe.as_os_str().to_os_string();
    os.push(".new");
    PathBuf::from(os)
}

/// Removes any leftover `.old` / `.new` files beside `current_exe` from a previous update.
pub fn cleanup_update_artifacts(current_exe: &Path) {
    remove_file_best_effort(&backup_exe_path(current_exe));
    remove_file_best_effort(&staging_exe_path(current_exe));
}

/// Atomically swaps `current_exe` with `staged_new_exe` via rename (`exe -> exe.old`, `exe.new -> exe`).
/// On Windows, renaming a currently running `.exe` is permitted by the OS.
/// Rolls back cleanly if the second rename fails so the user is never left without an executable.
///
/// # Errors
/// Returns a user-facing error message if `staged_new_exe` is missing or renaming fails.
pub fn apply_staged_executable(current_exe: &Path, staged_new_exe: &Path) -> Result<(), String> {
    if !staged_new_exe.is_file() {
        return Err("找不到已下載的新版本執行檔".to_string());
    }
    let old_path = backup_exe_path(current_exe);
    remove_file_best_effort(&old_path);

    fs::rename(current_exe, &old_path)
        .map_err(|e| format!("無法備份目前執行檔（資料夾可能沒有寫入權限）：{e}"))?;

    if let Err(e) = fs::rename(staged_new_exe, current_exe) {
        // Roll back immediately so the application remains intact.
        drop(fs::rename(&old_path, current_exe));
        return Err(format!("無法套用新版本執行檔（已自動復原）：{e}"));
    }

    Ok(())
}

/// Checks GitHub Releases over HTTPS for a newer version of `BaRenamer`.
///
/// # Errors
/// Returns a user-facing error message on network or response parsing failure.
pub fn check_latest_release() -> Result<UpdateCheckResult, String> {
    let body = http_get_text(GITHUB_LATEST_RELEASE_URL, true)?;
    parse_github_release_json(&body, CURRENT_VERSION)
}

/// Downloads the release `.exe` to `<current_exe>.new`, verifies PE header and SHA-256 checksum
/// (when `SHA256SUMS.txt` is published on the release), and returns the staged path.
///
/// # Errors
/// Returns a user-facing error message if the directory is not writable, download fails or is
/// cancelled, PE header is invalid, or SHA-256 verification fails.
pub fn download_and_verify_release<F>(
    info: &ReleaseInfo,
    current_exe: &Path,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<PathBuf, String>
where
    F: FnMut(u64, u64),
{
    let Some(parent) = current_exe.parent() else {
        return Err("無法取得程式所在目錄".to_string());
    };
    verify_dir_writable(parent)?;

    let expected_sha = if let Some(ref sums_url) = info.sha256sums_url {
        let sums_text = http_get_text(sums_url, false)?;
        let digest = parse_sha256_for_asset(&sums_text, &info.exe_asset_name).ok_or_else(|| {
            "SHA256SUMS.txt 缺少對應執行檔的校驗碼，為安全起見已中止更新".to_string()
        })?;
        Some(digest)
    } else {
        None
    };

    let staged = staging_exe_path(current_exe);
    remove_file_best_effort(&staged);

    if let Err(e) = http_download_file(
        &info.exe_download_url,
        &staged,
        info.exe_size,
        cancel,
        &mut on_progress,
    ) {
        remove_file_best_effort(&staged);
        return Err(e);
    }

    if let Err(e) = verify_downloaded_exe(&staged, expected_sha.as_deref()) {
        remove_file_best_effort(&staged);
        return Err(e);
    }

    Ok(staged)
}

fn verify_dir_writable(dir: &Path) -> Result<(), String> {
    let probe = dir.join(".barenamer_update_probe");
    fs::write(&probe, b"ok").map_err(|_| {
        "程式所在目錄沒有寫入權限（例如 Program Files），請點「前往 GitHub 頁面」手動更新。"
            .to_string()
    })?;
    remove_file_best_effort(&probe);
    Ok(())
}

fn verify_downloaded_exe(staged: &Path, expected_sha: Option<&str>) -> Result<(), String> {
    // Sanity check: Windows PE executable starts with "MZ".
    let mut magic = [0u8; 2];
    let ok_magic = File::open(staged)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && magic == *b"MZ";
    if !ok_magic {
        return Err("下載的檔案不是有效的 Windows 執行檔，已中止更新".to_string());
    }

    if let Some(expected) = expected_sha {
        let actual = compute_file_sha256(staged).map_err(|e| format!("計算檔案雜湊失敗：{e}"))?;
        if actual != expected {
            let exp_short = expected.get(..12).unwrap_or(expected);
            let act_short = actual.get(..12).unwrap_or(&actual);
            return Err(format!(
                "SHA-256 校驗不符（預期 {exp_short}…，實際 {act_short}…），已刪除下載檔"
            ));
        }
    }
    Ok(())
}

fn remove_file_best_effort(path: &Path) {
    // Best-effort cleanup of staging/probe/backup files; failure is non-fatal.
    drop(fs::remove_file(path));
}

#[cfg(windows)]
#[expect(unsafe_code, reason = "Windows native WinHTTP FFI client")]
mod winhttp_client {
    use super::validate_https_github_url;
    use std::ffi::c_void;
    use std::fs::File;
    use std::io::{BufWriter, Write};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_CONTENT_LENGTH,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_FLAG_NUMBER64, WINHTTP_QUERY_STATUS_CODE,
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
        WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetTimeouts,
    };
    use windows::core::{HSTRING, PCWSTR};

    struct HandleGuard(*mut c_void);

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned non-null WinHTTP handle closed exactly once on drop.
                drop(unsafe { WinHttpCloseHandle(self.0) });
            }
        }
    }

    /// Holds `WinHTTP` handles in child-before-parent drop order (`req` -> `connect` -> `session`).
    struct WinHttpRequest {
        req: HandleGuard,
        _connect: HandleGuard,
        _session: HandleGuard,
        content_len: u64,
    }

    fn open_get_request(
        url: &str,
        github_api_headers: bool,
        receive_timeout_ms: i32,
    ) -> Result<WinHttpRequest, String> {
        let (host, port, path) = validate_https_github_url(url)?;

        let agent = HSTRING::from(format!("BaRenamer/{}", super::CURRENT_VERSION));
        let host_h = HSTRING::from(host);
        let verb_h = HSTRING::from("GET");
        let path_h = HSTRING::from(path);

        // SAFETY: All HSTRING buffers outlive their WinHTTP calls; handles are wrapped in RAII guards.
        unsafe {
            let session_raw = WinHttpOpen(
                PCWSTR(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
            if session_raw.is_null() {
                return Err("無法初始化 Windows 網路連線 (WinHttpOpen)".to_string());
            }
            let session = HandleGuard(session_raw);
            drop(WinHttpSetTimeouts(
                session.0,
                10_000,
                15_000,
                15_000,
                receive_timeout_ms,
            ));

            let connect_raw = WinHttpConnect(session.0, PCWSTR(host_h.as_ptr()), port, 0);
            if connect_raw.is_null() {
                return Err(format!("無法連線至 {host}"));
            }
            let connect = HandleGuard(connect_raw);

            let req_raw = WinHttpOpenRequest(
                connect.0,
                PCWSTR(verb_h.as_ptr()),
                PCWSTR(path_h.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            );
            if req_raw.is_null() {
                return Err("無法建立 HTTPS 請求".to_string());
            }
            let req = HandleGuard(req_raw);

            let headers_wide: Vec<u16> = if github_api_headers {
                "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n"
                    .encode_utf16()
                    .collect()
            } else {
                "Accept: application/octet-stream, text/plain, */*\r\n"
                    .encode_utf16()
                    .collect()
            };

            WinHttpSendRequest(req.0, Some(&headers_wide), None, 0, 0, 0)
                .map_err(|e| format!("網路連線失敗（請確認網路或代理設定）：{e}"))?;
            WinHttpReceiveResponse(req.0, std::ptr::null_mut())
                .map_err(|e| format!("接收伺服器回應失敗：{e}"))?;

            check_status_code(req.0)?;
            let content_len = query_content_length(req.0);

            Ok(WinHttpRequest {
                req,
                _connect: connect,
                _session: session,
                content_len,
            })
        }
    }

    unsafe fn check_status_code(req_handle: *mut c_void) -> Result<(), String> {
        let mut status_code: u32 = 0;
        let mut status_len = u32::try_from(size_of::<u32>()).unwrap_or(4);
        let mut idx: u32 = 0;
        // SAFETY: `req_handle` is an open WinHTTP request with received response headers.
        unsafe {
            WinHttpQueryHeaders(
                req_handle,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&raw mut status_code).cast::<c_void>()),
                &raw mut status_len,
                &raw mut idx,
            )
            .map_err(|e| format!("讀取 HTTP 狀態碼失敗：{e}"))?;
        }

        if status_code == 403 {
            return Err(
                "GitHub API 請求受限（403 Rate Limit），請稍後再試或直接前往 GitHub 頁面"
                    .to_string(),
            );
        }
        if status_code == 404 {
            return Err("目前 GitHub 上找不到已發佈的正式版本 (404)".to_string());
        }
        if !(200..300).contains(&status_code) {
            return Err(format!("伺服器回傳錯誤狀態碼：HTTP {status_code}"));
        }
        Ok(())
    }

    unsafe fn query_content_length(req_handle: *mut c_void) -> u64 {
        let mut content_len: u64 = 0;
        let mut cl_size = u32::try_from(size_of::<u64>()).unwrap_or(8);
        let mut cl_idx: u32 = 0;
        // SAFETY: Optional Content-Length header; returns 0 if chunked or absent.
        if unsafe {
            WinHttpQueryHeaders(
                req_handle,
                WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER64,
                PCWSTR::null(),
                Some((&raw mut content_len).cast::<c_void>()),
                &raw mut cl_size,
                &raw mut cl_idx,
            )
        }
        .is_err()
        {
            return 0;
        }
        content_len
    }

    pub fn http_get_text(url: &str, github_api_headers: bool) -> Result<String, String> {
        let req = open_get_request(url, github_api_headers, 20_000)?;
        let mut bytes = Vec::with_capacity(8192);
        let mut buf = [0u8; 8192];

        // SAFETY: `req.req.0` is an open WinHTTP request handle; `buf` is valid for `to_read` bytes.
        unsafe {
            loop {
                let mut avail: u32 = 0;
                WinHttpQueryDataAvailable(req.req.0, &raw mut avail)
                    .map_err(|e| format!("讀取回應資料失敗：{e}"))?;
                if avail == 0 {
                    break;
                }
                let max_chunk = u32::try_from(buf.len()).unwrap_or(8192);
                let to_read = avail.min(max_chunk);
                let mut read: u32 = 0;
                WinHttpReadData(
                    req.req.0,
                    buf.as_mut_ptr().cast::<c_void>(),
                    to_read,
                    &raw mut read,
                )
                .map_err(|e| format!("讀取回應資料失敗：{e}"))?;
                if read == 0 {
                    break;
                }
                if let Some(chunk) = buf.get(..read as usize) {
                    bytes.extend_from_slice(chunk);
                }
                if bytes.len() > 2 * 1024 * 1024 {
                    return Err("回應內容過大".to_string());
                }
            }
        }

        String::from_utf8(bytes).map_err(|_| "伺服器回應非 UTF-8 文字".to_string())
    }

    pub fn http_download_file<F>(
        url: &str,
        dest: &Path,
        fallback_total: u64,
        cancel: &AtomicBool,
        on_progress: &mut F,
    ) -> Result<(), String>
    where
        F: FnMut(u64, u64),
    {
        let req = open_get_request(url, false, 60_000)?;
        let total = if req.content_len > 0 {
            req.content_len
        } else {
            fallback_total
        };

        let file = File::create(dest).map_err(|e| format!("無法建立暫存下載檔：{e}"))?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        let mut buf = vec![0u8; 32 * 1024].into_boxed_slice();
        let mut downloaded: u64 = 0;

        // SAFETY: `req.req.0` is an open WinHTTP request handle; `buf` is valid for `to_read` bytes.
        unsafe {
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err("已取消下載更新".to_string());
                }
                let mut avail: u32 = 0;
                WinHttpQueryDataAvailable(req.req.0, &raw mut avail)
                    .map_err(|e| format!("下載中斷：{e}"))?;
                if avail == 0 {
                    break;
                }
                let max_chunk = u32::try_from(buf.len()).unwrap_or(32 * 1024);
                let to_read = avail.min(max_chunk);
                let mut read: u32 = 0;
                WinHttpReadData(
                    req.req.0,
                    buf.as_mut_ptr().cast::<c_void>(),
                    to_read,
                    &raw mut read,
                )
                .map_err(|e| format!("下載讀取失敗：{e}"))?;
                if read == 0 {
                    break;
                }
                if let Some(chunk) = buf.get(..read as usize) {
                    writer
                        .write_all(chunk)
                        .map_err(|e| format!("寫入下載檔失敗：{e}"))?;
                }
                downloaded = downloaded.saturating_add(u64::from(read));
                on_progress(downloaded, total);
            }
        }
        writer.flush().map_err(|e| format!("寫入暫存檔失敗：{e}"))?;
        Ok(())
    }
}

#[cfg(windows)]
use winhttp_client::{http_download_file, http_get_text};

#[cfg(not(windows))]
fn http_get_text(_url: &str, _github_api_headers: bool) -> Result<String, String> {
    Err("自動更新目前僅支援 Windows 平台".to_string())
}

#[cfg(not(windows))]
fn http_download_file<F>(
    _url: &str,
    _dest: &Path,
    _fallback_total: u64,
    _cancel: &AtomicBool,
    _on_progress: &mut F,
) -> Result<(), String>
where
    F: FnMut(u64, u64),
{
    Err("自動更新目前僅支援 Windows 平台".to_string())
}
