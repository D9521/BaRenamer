//! Lightweight GitHub Releases auto-updater using native Windows `WinHTTP`
//! (respects Windows system proxy/VPN, zero extra TLS crates), SHA-256 verification,
//! and atomic rename-swap self-replacement for both Standard and Portable installs.

mod manifest;
mod winhttp;

pub use manifest::{
    ReleaseInfo, SemVer, UpdateCheckResult, compute_file_sha256, parse_github_release_json,
    parse_sha256_for_asset, validate_https_github_url,
};

use crate::core::util::{remove_file_best_effort, time_entropy_u64};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use winhttp::{http_download_file, http_get_text};

/// Maximum permitted update binary download size (100 MiB).
pub(super) const MAX_UPDATE_DOWNLOAD_BYTES: u64 = 100 * 1024 * 1024;

/// Current application version from `Cargo.toml`.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// GitHub repository `owner/repo` checked for updates.
pub const GITHUB_REPO: &str = "D9521/BaRenamer";

/// Latest release API endpoint.
pub const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/D9521/BaRenamer/releases/latest";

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
    validate_staged_path(current_exe, staged_new_exe)?;
    swap_staged_executable(current_exe, staged_new_exe)
}

/// Re-verifies PE header and SHA-256 digest of `staged_new_exe` immediately before atomically
/// swapping it into `current_exe`, closing the download-to-apply TOCTOU window.
///
/// # Errors
/// Returns a user-facing error message if path validation, PE/SHA-256 verification, or rename fails.
pub fn apply_verified_staged_executable(
    current_exe: &Path,
    staged_new_exe: &Path,
    expected_sha256: &str,
) -> Result<(), String> {
    validate_staged_path(current_exe, staged_new_exe)?;
    verify_downloaded_exe(staged_new_exe, expected_sha256)?;
    swap_staged_executable(current_exe, staged_new_exe)
}

fn validate_staged_path(current_exe: &Path, staged_new_exe: &Path) -> Result<(), String> {
    let staged_meta = fs::symlink_metadata(staged_new_exe)
        .map_err(|_| "找不到已下載的新版本執行檔".to_string())?;
    if !staged_meta.is_file() || staged_meta.file_type().is_symlink() {
        return Err("暫存更新檔無效或為符號連結，已中止套用".to_string());
    }
    if staged_new_exe.parent() != current_exe.parent() {
        return Err("暫存更新檔不在程式目錄內，已拒絕套用".to_string());
    }
    Ok(())
}

fn swap_staged_executable(current_exe: &Path, staged_new_exe: &Path) -> Result<(), String> {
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

/// Downloads the release `.exe` to `<current_exe>.new`, enforces PE header and mandatory
/// `SHA256SUMS.txt` verification, and returns the staged path.
///
/// # Errors
/// Returns a user-facing error message if the directory is not writable, `SHA256SUMS.txt` is
/// missing, download fails or is cancelled, PE header is invalid, or SHA-256 verification fails.
pub fn download_and_verify_release<F>(
    info: &ReleaseInfo,
    current_exe: &Path,
    cancel: &AtomicBool,
    on_progress: F,
) -> Result<PathBuf, String>
where
    F: FnMut(u64, u64),
{
    download_and_verify_release_with_hash(info, current_exe, cancel, on_progress)
        .map(|(staged, _)| staged)
}

/// Same as `download_and_verify_release`, also returning the verified lowercase SHA-256 hex digest
/// so the caller can re-verify immediately before atomic swap (`apply_verified_staged_executable`).
///
/// # Errors
/// Returns a user-facing error message if directory checks, download, or verification fails.
pub fn download_and_verify_release_with_hash<F>(
    info: &ReleaseInfo,
    current_exe: &Path,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<(PathBuf, String), String>
where
    F: FnMut(u64, u64),
{
    let Some(parent) = current_exe.parent() else {
        return Err("無法取得程式所在目錄".to_string());
    };
    verify_dir_writable(parent)?;

    let Some(ref sums_url) = info.sha256sums_url else {
        return Err(
            "此版本未提供 SHA256SUMS.txt 校驗檔，為安全起見已拒絕自動更新，請前往 GitHub 頁面手動下載。"
                .to_string(),
        );
    };
    let sums_text = http_get_text(sums_url, false)?;
    let expected_sha = parse_sha256_for_asset(&sums_text, &info.exe_asset_name)
        .ok_or_else(|| "SHA256SUMS.txt 缺少對應執行檔的校驗碼，為安全起見已中止更新".to_string())?;

    // Download into a unique nonce-scoped exclusive temp file before verifying and promoting to `.new`
    // to shrink the TOCTOU window and prevent symlink clobbering.
    let nonce = time_entropy_u64(u64::from(std::process::id()), 0xD00D_F00D_u64);
    let dl_temp = parent.join(format!(
        ".barenamer_dl_{}_{nonce:016x}.tmp",
        std::process::id()
    ));

    if let Err(e) = http_download_file(
        &info.exe_download_url,
        &dl_temp,
        info.exe_size,
        cancel,
        &mut on_progress,
    ) {
        remove_file_best_effort(&dl_temp);
        return Err(e);
    }

    if let Err(e) = verify_downloaded_exe(&dl_temp, &expected_sha) {
        remove_file_best_effort(&dl_temp);
        return Err(e);
    }

    let staged = staging_exe_path(current_exe);
    remove_file_best_effort(&staged);
    if let Err(e) = fs::rename(&dl_temp, &staged) {
        remove_file_best_effort(&dl_temp);
        return Err(format!("無法準備新版本暫存檔：{e}"));
    }

    Ok((staged, expected_sha))
}

fn verify_dir_writable(dir: &Path) -> Result<(), String> {
    const NO_PERM_MSG: &str =
        "程式所在目錄沒有寫入權限（例如 Program Files），請點「前往 GitHub 頁面」手動更新。";
    let nonce = time_entropy_u64(u64::from(std::process::id()), 0x51A7_E571_u64);
    let probe = dir.join(format!(
        ".barenamer_update_probe_{}_{nonce:016x}",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(|_| NO_PERM_MSG.to_string())?;
    let write_res = file.write_all(b"ok");
    drop(file);
    remove_file_best_effort(&probe);
    write_res.map_err(|_| NO_PERM_MSG.to_string())
}

fn verify_downloaded_exe(staged: &Path, expected_sha: &str) -> Result<(), String> {
    // Sanity check: Windows PE executable starts with "MZ".
    let mut magic = [0u8; 2];
    let ok_magic = File::open(staged)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && magic == *b"MZ";
    if !ok_magic {
        return Err("下載的檔案不是有效的 Windows 執行檔，已中止更新".to_string());
    }

    let actual = compute_file_sha256(staged).map_err(|e| format!("計算檔案雜湊失敗：{e}"))?;
    if actual != expected_sha {
        let exp_short = expected_sha.get(..12).unwrap_or(expected_sha);
        let act_short = actual.get(..12).unwrap_or(&actual);
        return Err(format!(
            "SHA-256 校驗不符（預期 {exp_short}…，實際 {act_short}…），已刪除下載檔"
        ));
    }
    Ok(())
}
