//! Native Windows `WinHTTP` HTTPS transport with strict per-hop redirect allowlist validation.

#[cfg(windows)]
#[expect(unsafe_code, reason = "Windows native WinHTTP FFI client")]
mod winhttp_client {
    use super::super::manifest::validate_https_github_url;
    use super::super::{CURRENT_VERSION, MAX_UPDATE_DOWNLOAD_BYTES};
    use std::ffi::c_void;
    use std::fs::OpenOptions;
    use std::io::{BufWriter, Write};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_QUERY_CONTENT_LENGTH,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_FLAG_NUMBER64, WINHTTP_QUERY_LOCATION,
        WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
        WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
        WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
    };
    use windows::core::{HSTRING, PCWSTR};

    const MAX_REDIRECTS: usize = 5;
    const MAX_TEXT_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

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

    enum HopOutcome {
        Ready(WinHttpRequest),
        Redirect(String),
    }

    fn open_get_request(
        url: &str,
        github_api_headers: bool,
        receive_timeout_ms: i32,
    ) -> Result<WinHttpRequest, String> {
        let mut current_url = url.to_string();
        for _ in 0..=MAX_REDIRECTS {
            let use_api_headers = github_api_headers
                && validate_https_github_url(&current_url)?
                    .0
                    .eq_ignore_ascii_case("api.github.com");
            match open_single_hop(&current_url, use_api_headers, receive_timeout_ms)? {
                HopOutcome::Ready(req) => return Ok(req),
                HopOutcome::Redirect(next_url) => {
                    validate_https_github_url(&next_url)?;
                    current_url = next_url;
                }
            }
        }
        Err("更新重導向次數過多，已中止下載".to_string())
    }

    fn open_single_hop(
        url: &str,
        github_api_headers: bool,
        receive_timeout_ms: i32,
    ) -> Result<HopOutcome, String> {
        let (host, port, path) = validate_https_github_url(url)?;
        let (session, connect, req) = create_https_request(host, port, path, receive_timeout_ms)?;
        send_and_receive(req.0, github_api_headers)?;

        // SAFETY: `req.0` has received response headers via `send_and_receive`.
        let status_code = unsafe { query_status_code(req.0)? };
        if matches!(status_code, 301 | 302 | 303 | 307 | 308) {
            // SAFETY: `req.0` is an open WinHTTP request with a 3xx redirect response.
            let next_url = unsafe { query_redirect_location(req.0, host)? };
            return Ok(HopOutcome::Redirect(next_url));
        }
        validate_final_status_code(status_code)?;
        // SAFETY: `req.0` is an open WinHTTP request with a 2xx response.
        let content_len = unsafe { query_content_length(req.0) };

        Ok(HopOutcome::Ready(WinHttpRequest {
            req,
            _connect: connect,
            _session: session,
            content_len,
        }))
    }

    fn create_https_request(
        host: &str,
        port: u16,
        path: &str,
        receive_timeout_ms: i32,
    ) -> Result<(HandleGuard, HandleGuard, HandleGuard), String> {
        let agent = HSTRING::from(format!("BaRenamer/{CURRENT_VERSION}"));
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
            disable_auto_redirect(req.0)?;
            Ok((session, connect, req))
        }
    }

    unsafe fn disable_auto_redirect(req_handle: *mut c_void) -> Result<(), String> {
        // Disable automatic redirects so every redirect hop is explicitly validated against
        // HTTPS + port 443 + `ALLOWED_HOSTS`.
        let no_redirect = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
        // SAFETY: `req_handle` is a valid open WinHTTP request handle.
        unsafe {
            WinHttpSetOption(
                Some(req_handle),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&no_redirect),
            )
            .map_err(|e| format!("無法套用安全重導向原則：{e}"))
        }
    }

    fn send_and_receive(req_handle: *mut c_void, github_api_headers: bool) -> Result<(), String> {
        let headers_wide: Vec<u16> = if github_api_headers {
            "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n"
                .encode_utf16()
                .collect()
        } else {
            "Accept: application/octet-stream, text/plain, */*\r\n"
                .encode_utf16()
                .collect()
        };
        // SAFETY: `req_handle` is a valid WinHTTP request handle; `headers_wide` outlives the call.
        unsafe {
            WinHttpSendRequest(req_handle, Some(&headers_wide), None, 0, 0, 0)
                .map_err(|e| format!("網路連線失敗（請確認網路或代理設定）：{e}"))?;
            WinHttpReceiveResponse(req_handle, std::ptr::null_mut())
                .map_err(|e| format!("接收伺服器回應失敗：{e}"))?;
        }
        Ok(())
    }

    unsafe fn query_status_code(req_handle: *mut c_void) -> Result<u32, String> {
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
        Ok(status_code)
    }

    unsafe fn query_redirect_location(
        req_handle: *mut c_void,
        current_host: &str,
    ) -> Result<String, String> {
        let mut wide = vec![0u16; 4096];
        let mut byte_len = u32::try_from(wide.len() * size_of::<u16>()).unwrap_or(8192);
        let mut idx: u32 = 0;
        // SAFETY: `req_handle` is an open WinHTTP request; `wide` holds `byte_len` bytes.
        unsafe {
            WinHttpQueryHeaders(
                req_handle,
                WINHTTP_QUERY_LOCATION,
                PCWSTR::null(),
                Some(wide.as_mut_ptr().cast::<c_void>()),
                &raw mut byte_len,
                &raw mut idx,
            )
            .map_err(|e| format!("讀取重導向目標失敗：{e}"))?;
        }
        let wide_len = (byte_len as usize) / size_of::<u16>();
        let raw = String::from_utf16(wide.get(..wide_len).unwrap_or(&[]))
            .map_err(|_| "重導向目標編碼無效".to_string())?;
        let trimmed = raw.trim_end_matches('\0').trim();
        if trimmed.starts_with('/') && !trimmed.starts_with("//") {
            return Ok(format!("https://{current_host}{trimmed}"));
        }
        Ok(trimmed.to_string())
    }

    fn validate_final_status_code(status_code: u32) -> Result<(), String> {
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

    fn read_winhttp_stream<F>(
        req_handle: *mut c_void,
        buf: &mut [u8],
        cancel: Option<&AtomicBool>,
        query_err_prefix: &str,
        read_err_prefix: &str,
        mut on_chunk: F,
    ) -> Result<(), String>
    where
        F: FnMut(&[u8]) -> Result<(), String>,
    {
        let max_chunk = u32::try_from(buf.len()).unwrap_or(8192);
        // SAFETY: `req_handle` is an open WinHTTP request handle; `buf` is valid for `to_read` bytes.
        unsafe {
            loop {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return Err("已取消下載更新".to_string());
                }
                let mut avail: u32 = 0;
                WinHttpQueryDataAvailable(req_handle, &raw mut avail)
                    .map_err(|e| format!("{query_err_prefix}：{e}"))?;
                if avail == 0 {
                    break;
                }
                let mut read: u32 = 0;
                WinHttpReadData(
                    req_handle,
                    buf.as_mut_ptr().cast::<c_void>(),
                    avail.min(max_chunk),
                    &raw mut read,
                )
                .map_err(|e| format!("{read_err_prefix}：{e}"))?;
                if read == 0 {
                    break;
                }
                if let Some(chunk) = buf.get(..read as usize) {
                    on_chunk(chunk)?;
                }
            }
        }
        Ok(())
    }

    pub fn http_get_text(url: &str, github_api_headers: bool) -> Result<String, String> {
        let req = open_get_request(url, github_api_headers, 20_000)?;
        let mut bytes = Vec::with_capacity(8192);
        let mut buf = [0u8; 8192];

        read_winhttp_stream(
            req.req.0,
            &mut buf,
            None,
            "讀取回應資料失敗",
            "讀取回應資料失敗",
            |chunk| {
                bytes.extend_from_slice(chunk);
                if bytes.len() > MAX_TEXT_RESPONSE_BYTES {
                    return Err("回應內容過大".to_string());
                }
                Ok(())
            },
        )?;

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
        if req.content_len > MAX_UPDATE_DOWNLOAD_BYTES {
            return Err("更新檔體積超過安全上限（100 MiB），已中止下載".to_string());
        }
        let total = if req.content_len > 0 {
            req.content_len
        } else {
            fallback_total
        };

        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dest)
            .map_err(|e| format!("無法建立暫存下載檔：{e}"))?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        let mut buf = vec![0u8; 32 * 1024].into_boxed_slice();
        let mut downloaded: u64 = 0;

        read_winhttp_stream(
            req.req.0,
            &mut buf,
            Some(cancel),
            "下載中斷",
            "下載讀取失敗",
            |chunk| {
                downloaded = downloaded.saturating_add(u64::try_from(chunk.len()).unwrap_or(0));
                if downloaded > MAX_UPDATE_DOWNLOAD_BYTES {
                    return Err("更新檔體積超過安全上限（100 MiB），已中止下載".to_string());
                }
                writer
                    .write_all(chunk)
                    .map_err(|e| format!("寫入下載檔失敗：{e}"))?;
                on_progress(downloaded, total);
                Ok(())
            },
        )?;

        writer.flush().map_err(|e| format!("寫入暫存檔失敗：{e}"))?;
        Ok(())
    }
}

#[cfg(windows)]
pub(super) use winhttp_client::{http_download_file, http_get_text};

#[cfg(not(windows))]
pub(super) fn http_get_text(_url: &str, _github_api_headers: bool) -> Result<String, String> {
    Err("自動更新目前僅支援 Windows 平台".to_string())
}

#[cfg(not(windows))]
pub(super) fn http_download_file<F>(
    _url: &str,
    _dest: &std::path::Path,
    _fallback_total: u64,
    _cancel: &std::sync::atomic::AtomicBool,
    _on_progress: &mut F,
) -> Result<(), String>
where
    F: FnMut(u64, u64),
{
    Err("自動更新目前僅支援 Windows 平台".to_string())
}
