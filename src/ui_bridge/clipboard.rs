//! Native Windows clipboard helpers (zero extra crates):
//! - `copy_text`: copy filename / text to Windows clipboard (`CF_UNICODETEXT`)
//! - `read_paths`: read copied files (`CF_HDROP`) from Explorer or file path lines from text

use std::path::PathBuf;

#[cfg(windows)]
#[expect(unsafe_code, reason = "Windows Win32 clipboard FFI")]
mod imp {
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
        let byte_len = wide.len().saturating_mul(size_of::<u16>());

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
        let Ok(_clip) = ClipboardGuard::open() else {
            return Vec::new();
        };

        if let Some(paths) = read_hdrop_paths() {
            return paths;
        }
        read_text_paths()
    }

    fn read_hdrop_paths() -> Option<Vec<PathBuf>> {
        // SAFETY: Clipboard is open; `HDROP` handle stays valid until `CloseClipboard`.
        unsafe {
            IsClipboardFormatAvailable(CF_HDROP).ok()?;
            let handle = GetClipboardData(CF_HDROP).ok()?;
            if handle.is_invalid() {
                return None;
            }
            let hdrop = HDROP(handle.0);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            let mut paths = Vec::with_capacity(count as usize);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len == 0 {
                    continue;
                }
                let mut buf = vec![0u16; (len as usize) + 1];
                let copied = DragQueryFileW(hdrop, i, Some(&mut buf));
                if let Some(slice) = buf.get(..copied as usize).filter(|s| !s.is_empty()) {
                    let p = PathBuf::from(String::from_utf16_lossy(slice));
                    if p.exists() {
                        paths.push(p);
                    }
                }
            }
            Some(paths)
        }
    }

    fn read_text_paths() -> Vec<PathBuf> {
        let mut paths = Vec::new();
        // SAFETY: Clipboard is open; `GlobalSize` bounds the slice read before scanning for NUL.
        let text = unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
                return paths;
            }
            let Ok(handle) = GetClipboardData(CF_UNICODETEXT) else {
                return paths;
            };
            if handle.is_invalid() {
                return paths;
            }
            let hglobal = HGLOBAL(handle.0);
            let max_u16 = (GlobalSize(hglobal) / size_of::<u16>()).min(MAX_CLIPBOARD_U16);
            if max_u16 == 0 {
                return paths;
            }
            let ptr = GlobalLock(hglobal).cast::<u16>();
            if ptr.is_null() {
                return paths;
            }
            let raw_slice = std::slice::from_raw_parts(ptr, max_u16);
            let nul_pos = raw_slice.iter().position(|&c| c == 0).unwrap_or(max_u16);
            let decoded = String::from_utf16_lossy(raw_slice.get(..nul_pos).unwrap_or(&[]));
            drop(GlobalUnlock(hglobal));
            decoded
        };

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
        paths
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
