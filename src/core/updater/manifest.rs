//! GitHub Release manifest parsing, `SemVer` comparison, HTTPS URL validation, and SHA-256 checks.

use crate::core::error::CoreError;
use crate::core::util::{SHA256_BUF_SIZE, compute_file_sha256_hex_with_buf};
use serde::Deserialize;
use std::path::Path;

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
    let (exe_asset_name, exe_download_url, exe_size, sha256sums_url) =
        select_release_assets(&payload.assets, &payload.tag_name)?;

    Ok(UpdateCheckResult::Available(ReleaseInfo {
        tag_name: payload.tag_name,
        version: remote_ver,
        html_url: payload.html_url,
        notes: payload.body.unwrap_or_default().trim().to_string(),
        exe_asset_name,
        exe_download_url,
        exe_size,
        sha256sums_url,
    }))
}

fn select_release_assets(
    assets: &[GhAssetPayload],
    tag_name: &str,
) -> Result<(String, String, u64, Option<String>), String> {
    let exe_asset = assets
        .iter()
        .find(|a| {
            let lower = a.name.to_ascii_lowercase();
            Path::new(&lower)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
                && lower.contains("barenamer")
        })
        .ok_or_else(|| format!("版本 {tag_name} 尚未包含 Windows .exe 安裝檔"))?;
    validate_https_github_url(&exe_asset.browser_download_url)?;

    let sha_url = assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .map(|a| a.browser_download_url.clone());
    if let Some(ref u) = sha_url {
        validate_https_github_url(u)?;
    }
    Ok((
        exe_asset.name.clone(),
        exe_asset.browser_download_url.clone(),
        exe_asset.size,
        sha_url,
    ))
}

/// Validates that `url` uses HTTPS and points to a trusted GitHub host.
///
/// # Errors
/// Returns an error message if `url` is not HTTPS, has an invalid port, or uses an untrusted host.
pub fn validate_https_github_url(url: &str) -> Result<(&str, u16, &str), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "更新網址必須使用 HTTPS 安全連線".to_string())?;
    if rest.chars().any(char::is_control) {
        return Err("更新網址包含無效控制字元".to_string());
    }
    let (authority, path_and_query) = match rest.find(['/', '?', '#']) {
        Some(idx) => rest.split_at(idx),
        None => (rest, "/"),
    };
    if authority.contains('@') {
        return Err("更新網址不可包含認證資訊".to_string());
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (
            h,
            p.parse::<u16>()
                .map_err(|_| "更新網址埠號無效".to_string())?,
        ),
        None => (authority, 443),
    };
    if port != 443 {
        return Err(format!("更新網址僅允許 HTTPS 標準埠號 443（收到 {port}）"));
    }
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
    let mut buf = vec![0u8; SHA256_BUF_SIZE].into_boxed_slice();
    compute_file_sha256_hex_with_buf(path, &mut buf).map_err(|e| CoreError::io(path, e))
}
