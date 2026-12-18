//! Native Windows clipboard helpers (zero extra crates):
//! - `copy_text`: copy filename / text to Windows clipboard (`CF_UNICODETEXT`)
//! - `read_paths`: read copied files (`CF_HDROP`) from Explorer or file path lines from text

use std::path::PathBuf;

/// Copies UTF-8 text to the system clipboard.
#[cfg(windows)]
pub fn copy_text(text: &str) -> Result<(), String> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};

    const CF_UNICODETEXT: u32 = 13;

    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    unsafe {
        OpenClipboard(None).map_err(|e| format!("無法開啟剪貼簿：{e}"))?;
        let res = (|| -> Result<(), String> {
            EmptyClipboard().map_err(|e| format!("無法清空剪貼簿：{e}"))?;
            let hglobal = GlobalAlloc(GMEM_MOVEABLE, byte_len)
                .map_err(|e| format!("無法配置剪貼簿記憶體：{e}"))?;
            let ptr = GlobalLock(hglobal);
            if ptr.is_null() {
                return Err("無法鎖定剪貼簿記憶體".to_string());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr as *mut u16, wide.len());
            let _ = GlobalUnlock(hglobal);
            SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hglobal.0)))
                .map_err(|e| format!("寫入剪貼簿失敗：{e}"))?;
            Ok(())
        })();
        let _ = CloseClipboard();
        res
    }
}

#[cfg(not(windows))]
pub fn copy_text(_text: &str) -> Result<(), String> {
    Err("剪貼簿複製目前僅支援 Windows 平台".to_string())
}

/// Reads copied files from Windows Explorer (`CF_HDROP`), or falls back to parsing existing
/// filesystem paths from clipboard text lines (`CF_UNICODETEXT`).
#[cfg(windows)]
pub fn read_paths() -> Vec<PathBuf> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    const CF_UNICODETEXT: u32 = 13;
    const CF_HDROP: u32 = 15;

    let mut paths = Vec::new();
    unsafe {
        if OpenClipboard(None).is_err() {
            return paths;
        }

        if IsClipboardFormatAvailable(CF_HDROP).is_ok()
            && let Ok(handle) = GetClipboardData(CF_HDROP)
            && !handle.is_invalid()
        {
            let hdrop = HDROP(handle.0);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len == 0 {
                    continue;
                }
                let mut buf = vec![0u16; (len as usize) + 1];
                let copied = DragQueryFileW(hdrop, i, Some(&mut buf));
                if copied > 0 {
                    let s = String::from_utf16_lossy(&buf[..copied as usize]);
                    let p = PathBuf::from(s);
                    if p.exists() {
                        paths.push(p);
                    }
                }
            }
        } else if IsClipboardFormatAvailable(CF_UNICODETEXT).is_ok()
            && let Ok(handle) = GetClipboardData(CF_UNICODETEXT)
            && !handle.is_invalid()
        {
            let hglobal = HGLOBAL(handle.0);
            let ptr = GlobalLock(hglobal) as *const u16;
            if !ptr.is_null() {
                let mut len = 0usize;
                while *ptr.add(len) != 0 && len < 1_000_000 {
                    len += 1;
                }
                let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                let _ = GlobalUnlock(hglobal);
                for raw_line in text.lines() {
                    let cleaned = raw_line.trim().trim_matches('"');
                    if cleaned.is_empty() {
                        continue;
                    }
                    let p = PathBuf::from(cleaned);
                    if p.exists() {
                        paths.push(p);
                    }
                }
            }
        }

        let _ = CloseClipboard();
    }
    paths
}

#[cfg(not(windows))]
pub fn read_paths() -> Vec<PathBuf> {
    Vec::new()
}
