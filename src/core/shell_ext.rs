//! Windows Explorer right-click context menu integration under `HKCU\Software\Classes`
//! (per-user registration, zero UAC / administrator privilege required).

use crate::core::error::CoreError;
use std::path::{Path, PathBuf};

/// One registry verb specification for Windows Explorer context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenuSpec {
    pub key_path: String,
    pub label: String,
    pub icon: String,
    pub command: String,
    pub multi_select_model: &'static str,
}

const MENU_LABEL_ITEM: &str = "使用 BaRenamer 批量重命名";
const MENU_LABEL_BG: &str = "使用 BaRenamer 批量重命名此資料夾";
#[cfg(windows)]
const CONTEXT_MENU_KEY_PATHS: &[&str] = &[
    r"Software\Classes\*\shell\BaRenamer",
    r"Software\Classes\Directory\shell\BaRenamer",
    r"Software\Classes\Directory\Background\shell\BaRenamer",
];

/// Recovers a clean `PathBuf` from Windows Explorer shell verb arguments.
///
/// On Windows drive roots (e.g. `D:\`), `Directory\Background` passes `"%V"` as `"D:\"`,
/// where the trailing backslash escapes the closing quote and `std::env::args()` delivers `D:"`.
/// This normalizes `X:"` (or `X:\.`) back to `X:\` while leaving all other paths untouched.
#[must_use]
pub fn normalize_shell_arg_path(raw: &str) -> PathBuf {
    let bytes = raw.as_bytes();
    if bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'"' {
        return PathBuf::from(format!("{}:\\", char::from(bytes[0])));
    }
    let trimmed = raw.strip_suffix(r"\.").unwrap_or(raw);
    if trimmed.len() == 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':'
    {
        return PathBuf::from(format!("{trimmed}\\"));
    }
    PathBuf::from(trimmed)
}

/// Builds the deterministic HKCU registry entries for files, folders, and folder backgrounds.
///
/// Uses `MultiSelectModel = "Document"` so Windows Explorer invokes the verb for EVERY selected
/// file/folder (instead of `"Player"`, which only sends the 1st item without a COM handler).
/// Our single-instance loopback IPC automatically coalesces all invoked paths into one window.
#[must_use]
pub fn build_context_menu_specs(exe_path: &Path) -> Vec<ContextMenuSpec> {
    let exe = exe_path.to_string_lossy();
    let icon = format!("\"{exe}\",0");
    vec![
        ContextMenuSpec {
            key_path: r"Software\Classes\*\shell\BaRenamer".to_string(),
            label: MENU_LABEL_ITEM.to_string(),
            icon: icon.clone(),
            command: format!("\"{exe}\" \"%1\""),
            multi_select_model: "Document",
        },
        ContextMenuSpec {
            key_path: r"Software\Classes\Directory\shell\BaRenamer".to_string(),
            label: MENU_LABEL_ITEM.to_string(),
            icon: icon.clone(),
            command: format!("\"{exe}\" \"%1\""),
            multi_select_model: "Document",
        },
        ContextMenuSpec {
            key_path: r"Software\Classes\Directory\Background\shell\BaRenamer".to_string(),
            label: MENU_LABEL_BG.to_string(),
            icon,
            command: format!("\"{exe}\" \"%V\""),
            multi_select_model: "Document",
        },
    ]
}

/// Registers `BaRenamer` into the current user's Windows Explorer right-click context menu.
///
/// # Errors
/// Returns `CoreError::Registry` if writing to `HKCU\Software\Classes` fails.
#[cfg(windows)]
pub fn register_context_menu(exe_path: &Path) -> Result<(), CoreError> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    for spec in build_context_menu_specs(exe_path) {
        let (key, _) = hkcu
            .create_subkey(&spec.key_path)
            .map_err(|e| CoreError::Registry(e.to_string()))?;
        key.set_value("", &spec.label)
            .map_err(|e| CoreError::Registry(e.to_string()))?;
        key.set_value("Icon", &spec.icon)
            .map_err(|e| CoreError::Registry(e.to_string()))?;
        key.set_value("MultiSelectModel", &spec.multi_select_model)
            .map_err(|e| CoreError::Registry(e.to_string()))?;

        let (cmd_key, _) = key
            .create_subkey("command")
            .map_err(|e| CoreError::Registry(e.to_string()))?;
        cmd_key
            .set_value("", &spec.command)
            .map_err(|e| CoreError::Registry(e.to_string()))?;
    }
    Ok(())
}

/// Removes `BaRenamer` from the current user's Windows Explorer right-click context menu.
///
/// # Errors
/// Returns `CoreError::Registry` if deleting the registry keys fails for a reason other than `NotFound`.
#[cfg(windows)]
pub fn unregister_context_menu() -> Result<(), CoreError> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    for path in CONTEXT_MENU_KEY_PATHS {
        match hkcu.delete_subkey_all(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(CoreError::Registry(e.to_string())),
        }
    }
    Ok(())
}

/// Checks whether `BaRenamer` is currently registered in `HKCU\Software\Classes`.
#[cfg(windows)]
#[must_use]
pub fn is_context_menu_registered() -> bool {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    hkcu.open_subkey(r"Software\Classes\*\shell\BaRenamer\command")
        .is_ok()
        && hkcu
            .open_subkey(r"Software\Classes\Directory\shell\BaRenamer\command")
            .is_ok()
}

/// If the context menu is already registered, silently refreshes its executable path &
/// `MultiSelectModel = "Document"` ONLY when existing HKCU registry values actually differ.
#[cfg(windows)]
pub fn refresh_context_menu_if_registered(exe_path: &Path) {
    if !is_context_menu_registered() || context_menu_matches_specs(exe_path) {
        return;
    }
    // Best-effort silent refresh on startup; user can retry explicitly in Settings.
    drop(register_context_menu(exe_path));
}

#[cfg(windows)]
fn context_menu_matches_specs(exe_path: &Path) -> bool {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    for spec in build_context_menu_specs(exe_path) {
        let Ok(key) = hkcu.open_subkey(&spec.key_path) else {
            return false;
        };
        let label_ok = key.get_value::<String, _>("").ok().as_deref() == Some(spec.label.as_str());
        let icon_ok =
            key.get_value::<String, _>("Icon").ok().as_deref() == Some(spec.icon.as_str());
        let model_ok = key
            .get_value::<String, _>("MultiSelectModel")
            .ok()
            .as_deref()
            == Some(spec.multi_select_model);
        let cmd_ok = key
            .open_subkey("command")
            .ok()
            .and_then(|cmd| cmd.get_value::<String, _>("").ok())
            .as_deref()
            == Some(spec.command.as_str());
        if !(label_ok && icon_ok && model_ok && cmd_ok) {
            return false;
        }
    }
    true
}

#[cfg(not(windows))]
pub fn refresh_context_menu_if_registered(_exe_path: &Path) {}

/// # Errors
/// Always returns `CoreError::Registry` on non-Windows platforms.
#[cfg(not(windows))]
pub fn register_context_menu(_exe_path: &Path) -> Result<(), CoreError> {
    Err(CoreError::Registry(
        "右鍵選單註冊僅支援 Windows 平台".to_string(),
    ))
}

/// # Errors
/// Always returns `Ok(())` on non-Windows platforms.
#[cfg(not(windows))]
pub fn unregister_context_menu() -> Result<(), CoreError> {
    Ok(())
}

#[cfg(not(windows))]
#[must_use]
pub fn is_context_menu_registered() -> bool {
    false
}
