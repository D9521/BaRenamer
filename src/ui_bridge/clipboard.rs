//! Native Windows clipboard helpers (zero extra crates):
//! - `copy_text`: copy filename / text to Windows clipboard (`CF_UNICODETEXT`)
//! - `read_paths`: read copied files (`CF_HDROP`) from Explorer or file path lines from text

use std::path::PathBuf;

#[cfg(windows)]
#[expect(unsafe_code, reason = "Windows Win32 clipboard FFI")]
mod imp {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
        OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    const CF_UNICODETEXT: u32 = 13;
    const CF_HDROP: u32 = 15;
    const MAX_CLIPBOARD_U16: usize = 1_000_000;
    const MAX_CLIPBOARD_PATHS: usize = 50_000;
    const MAX_HDROP_PATH_U16: usize = 32_768;

    struct ClipboardGuard;

    impl ClipboardGuard {
        fn open() -> Result<Self, String> {
            // SAFETY: Standard Win32 clipboard lock for the current process without an owner HWND.
            unsafe { OpenClipboard(None) }.map_err(|e| format!("無法開啟剪貼簿：{e}"))?;
            Ok(Self)
        }
    }

    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            // SAFETY: Paired with a successful `OpenClipboard` on the same thread.
            drop(unsafe { CloseClipboard() });
        }
    }

    /// Owns a `GlobalAlloc` handle until ownership is transferred to `SetClipboardData`.
    struct OwnedGlobal(Option<HGLOBAL>);

    impl OwnedGlobal {
        fn alloc(bytes: usize) -> Result<Self, String> {
            // SAFETY: Allocates moveable zero-initialized global memory for clipboard transfer.
            let hglobal = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) }
                .map_err(|e| format!("無法配置剪貼簿記憶體：{e}"))?;
            Ok(Self(Some(hglobal)))
        }

        fn handle(&self) -> Option<HGLOBAL> {
            self.0
        }

        fn disarm(&mut self) {
            self.0 = None;
        }
    }

    impl Drop for OwnedGlobal {
        fn drop(&mut self) {
            if let Some(hglobal) = self.0.take() {
                // SAFETY: Only reached when ownership was NOT transferred to `SetClipboardData`.
                drop(unsafe { GlobalFree(Some(hglobal)) });
            }
        }
    }

    pub fn copy_text(text: &str) -> Result<(), String> {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let byte_len = wide
            .len()
            .checked_mul(size_of::<u16>())
            .ok_or_else(|| "文字長度超過剪貼簿配置上限".to_string())?;

        let _clip = ClipboardGuard::open()?;
        // SAFETY: Clipboard is open and owned by `_clip`.
        unsafe {
            EmptyClipboard().map_err(|e| format!("無法清空剪貼簿：{e}"))?;
        }

        let mut mem = OwnedGlobal::alloc(byte_len)?;
        let Some(hglobal) = mem.handle() else {
            return Err("無法配置剪貼簿記憶體".to_string());
        };

        // SAFETY: `hglobal` was freshly allocated with `byte_len` bytes for `wide`.
        unsafe {
            let ptr = GlobalLock(hglobal);
            if ptr.is_null() {
                return Err("無法鎖定剪貼簿記憶體".to_string());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr.cast::<u16>(), wide.len());
            drop(GlobalUnlock(hglobal));

            SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hglobal.0)))
                .map_err(|e| format!("寫入剪貼簿失敗：{e}"))?;
        }

        // Ownership transferred to Windows clipboard; do not free `hglobal`.
        mem.disarm();
        Ok(())
    }

    pub fn read_paths() -> Vec<PathBuf> {
        // Release the global Windows clipboard lock BEFORE touching disk (`path.exists()`).
        let candidates = {
            let Ok(_clip) = ClipboardGuard::open() else {
                return Vec::new();
            };
            read_hdrop_candidates().unwrap_or_else(read_text_candidates)
        };
        candidates.into_iter().filter(|p| p.exists()).collect()
    }

    fn read_hdrop_candidates() -> Option<Vec<PathBuf>> {
        // SAFETY: Clipboard is open; `HDROP` handle stays valid until `CloseClipboard`.
        unsafe {
            IsClipboardFormatAvailable(CF_HDROP).ok()?;
            let handle = GetClipboardData(CF_HDROP).ok()?;
            if handle.is_invalid() {
                return None;
            }
            let hdrop = HDROP(handle.0);
            let total = usize::try_from(DragQueryFileW(hdrop, u32::MAX, None))
                .unwrap_or(0)
                .min(MAX_CLIPBOARD_PATHS);
            let mut paths = Vec::with_capacity(total.min(4096));
            for i in 0..total {
                let Ok(idx) = u32::try_from(i) else {
                    break;
                };
                if let Some(p) = query_hdrop_path(hdrop, idx) {
                    paths.push(p);
                }
            }
            Some(paths)
        }
    }

    unsafe fn query_hdrop_path(hdrop: HDROP, index: u32) -> Option<PathBuf> {
        // SAFETY: `hdrop` is a valid `HDROP` handle owned by the currently open clipboard.
        let len = usize::try_from(unsafe { DragQueryFileW(hdrop, index, None) }).ok()?;
        if len == 0 || len > MAX_HDROP_PATH_U16 {
            return None;
        }
        let mut buf = vec![0u16; len + 1];
        // SAFETY: `buf` has space for `len + 1` UTF-16 code units including NUL terminator.
        let copied =
            usize::try_from(unsafe { DragQueryFileW(hdrop, index, Some(&mut buf)) }).ok()?;
        let slice = buf.get(..copied).filter(|s| !s.is_empty())?;
        Some(PathBuf::from(OsString::from_wide(slice)))
    }

    fn read_text_candidates() -> Vec<PathBuf> {
        let Some(text) = read_clipboard_unicode_text() else {
            return Vec::new();
        };
        text.lines()
            .take(MAX_CLIPBOARD_PATHS)
            .map(|raw| raw.trim().trim_matches('"'))
            .filter(|cleaned| !cleaned.is_empty())
            .map(PathBuf::from)
            .collect()
    }

    fn read_clipboard_unicode_text() -> Option<String> {
        // SAFETY: Clipboard is open; `GlobalSize` bounds the slice read before scanning for NUL.
        unsafe {
            IsClipboardFormatAvailable(CF_UNICODETEXT).ok()?;
            let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
            if handle.is_invalid() {
                return None;
            }
            let hglobal = HGLOBAL(handle.0);
            let max_u16 = (GlobalSize(hglobal) / size_of::<u16>()).min(MAX_CLIPBOARD_U16);
            if max_u16 == 0 {
                return None;
            }
            let ptr = GlobalLock(hglobal).cast::<u16>();
            if ptr.is_null() {
                return None;
            }
            let raw_slice = std::slice::from_raw_parts(ptr, max_u16);
            let nul_pos = raw_slice.iter().position(|&c| c == 0).unwrap_or(max_u16);
            let decoded = String::from_utf16_lossy(raw_slice.get(..nul_pos).unwrap_or(&[]));
            drop(GlobalUnlock(hglobal));
            Some(decoded)
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::PathBuf;

    pub fn copy_text(_text: &str) -> Result<(), String> {
        Err("剪貼簿複製目前僅支援 Windows 平台".to_string())
    }

    pub fn read_paths() -> Vec<PathBuf> {
        Vec::new()
    }
}

/// Copies UTF-8 text to the system clipboard.
pub fn copy_text(text: &str) -> Result<(), String> {
    imp::copy_text(text)
}

/// Reads copied files from Windows Explorer (`CF_HDROP`), or falls back to parsing existing
/// filesystem paths from clipboard text lines (`CF_UNICODETEXT`).
pub fn read_paths() -> Vec<PathBuf> {
    imp::read_paths()
}
