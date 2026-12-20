use std::ffi::c_void;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
struct HttpTimeouts {
    resolve_ms: i32,
    connect_ms: i32,
    send_ms: i32,
    receive_ms: i32,
}

const TIMEOUTS_METADATA: HttpTimeouts = HttpTimeouts {
    resolve_ms: 5_000,
    connect_ms: 7_000,
    send_ms: 10_000,
    receive_ms: 12_000,
};

const TIMEOUTS_DOWNLOAD: HttpTimeouts = HttpTimeouts {
    resolve_ms: 5_000,
    connect_ms: 8_000,
    send_ms: 15_000,
    receive_ms: 20_000,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHttpsUrl {
    pub host: String,
    pub port: u16,
    pub path_and_query: String,
}

/// Strictly parses an HTTPS URL into host, port, and path+query components.
pub fn parse_https_url(url: &str) -> Result<ParsedHttpsUrl, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("URL содержит недопустимые символы".to_string());
    }
    let rest = trimmed
        .strip_prefix("https://")
        .ok_or_else(|| "Поддерживаются только HTTPS-адреса".to_string())?;
    let (authority, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err("Некорректный авторитет в URL".to_string());
    }
    let (host, port) = if let Some((h, p_str)) = authority.rsplit_once(':') {
        let port = p_str
            .parse::<u16>()
            .map_err(|_| "Некорректный порт в URL".to_string())?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), 443)
    };
    if host.is_empty() {
        return Err("Пустое имя хоста в URL".to_string());
    }
    Ok(ParsedHttpsUrl {
        host,
        port,
        path_and_query: if path_part.is_empty() {
            "/".to_string()
        } else {
            path_part.to_string()
        },
    })
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Networking::WinHttp::{
        WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
        WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
        WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NAMED_PROXY,
        WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
        WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
        WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP, WINHTTP_QUERY_CONTENT_LENGTH,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    };

    struct WinHttpGuard(*mut c_void);

    impl Drop for WinHttpGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Valid WinHTTP handle opened cleanly and owned by this guard.
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    fn to_utf16_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn detect_env_proxy() -> Option<String> {
        for var in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
            if let Ok(val) = std::env::var(var) {
                let clean = val.trim();
                if !clean.is_empty() {
                    let stripped = clean
                        .strip_prefix("http://")
                        .or_else(|| clean.strip_prefix("https://"))
                        .unwrap_or(clean);
                    return Some(stripped.trim_end_matches('/').to_string());
                }
            }
        }
        None
    }

    enum ProxyMode<'a> {
        Direct,
        Auto,
        Named(&'a str),
    }

    fn stream_https_get_once(
        parsed: &ParsedHttpsUrl,
        accept: Option<&str>,
        max_bytes: usize,
        timeouts: HttpTimeouts,
        proxy_mode: ProxyMode<'_>,
        sink: &mut impl Write,
        mut on_progress: impl FnMut(u64, Option<u64>),
    ) -> Result<u64, String> {
        let ua_w = to_utf16_nul("LocalMulti/0.6");
        let proxy_w = match proxy_mode {
            ProxyMode::Named(cfg) => Some(to_utf16_nul(cfg)),
            ProxyMode::Direct | ProxyMode::Auto => None,
        };

        // SAFETY: WinHTTP synchronous session -> connect -> request -> read stream with RAII handle cleanup.
        unsafe {
            let (access_type, proxy_ptr) = match proxy_mode {
                ProxyMode::Named(_) => (
                    WINHTTP_ACCESS_TYPE_NAMED_PROXY,
                    proxy_w.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
                ),
                ProxyMode::Direct => (WINHTTP_ACCESS_TYPE_NO_PROXY, std::ptr::null()),
                ProxyMode::Auto => (WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null()),
            };

            let h_session = WinHttpOpen(ua_w.as_ptr(), access_type, proxy_ptr, std::ptr::null(), 0);
            if h_session.is_null() {
                return Err(format!("Ошибка WinHttpOpen (код {})", GetLastError()));
            }
            let _g_session = WinHttpGuard(h_session);

            let _ = WinHttpSetTimeouts(
                h_session,
                timeouts.resolve_ms,
                timeouts.connect_ms,
                timeouts.send_ms,
                timeouts.receive_ms,
            );
            let mut redir_policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
            let _ = WinHttpSetOption(
                h_session,
                WINHTTP_OPTION_REDIRECT_POLICY,
                (&mut redir_policy as *mut u32) as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );

            let host_w = to_utf16_nul(&parsed.host);
            let h_connect = WinHttpConnect(h_session, host_w.as_ptr(), parsed.port, 0);
            if h_connect.is_null() {
                return Err(format!(
                    "Не удалось подключиться к {} (код {})",
                    parsed.host,
                    GetLastError()
                ));
            }
            let _g_connect = WinHttpGuard(h_connect);

            let verb_w = to_utf16_nul("GET");
            let path_w = to_utf16_nul(&parsed.path_and_query);
            let h_req = WinHttpOpenRequest(
                h_connect,
                verb_w.as_ptr(),
                path_w.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            );
            if h_req.is_null() {
                return Err(format!(
                    "Ошибка WinHttpOpenRequest (код {})",
                    GetLastError()
                ));
            }
            let _g_req = WinHttpGuard(h_req);

            if let Some(acc) = accept {
                let hdr_w = to_utf16_nul(&format!("Accept: {acc}\r\n"));
                let _ = WinHttpAddRequestHeaders(
                    h_req,
                    hdr_w.as_ptr(),
                    u32::MAX,
                    WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                );
            }

            if WinHttpSendRequest(h_req, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0) == 0 {
                let code = GetLastError();
                return Err(format!(
                    "Таймаут или ошибка TLS/сети при обращении к {} (WinHTTP код {}).",
                    parsed.host, code
                ));
            }

            if WinHttpReceiveResponse(h_req, std::ptr::null_mut()) == 0 {
                let code = GetLastError();
                return Err(format!(
                    "Нет ответа от {} (WinHTTP код {}).",
                    parsed.host, code
                ));
            }

            let mut status_code: u32 = 0;
            let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
            let _ = WinHttpQueryHeaders(
                h_req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                (&mut status_code as *mut u32) as *mut c_void,
                &mut status_len,
                std::ptr::null_mut(),
            );
            if !(200..300).contains(&status_code) {
                return Err(format!(
                    "Сервер {} вернул HTTP {}",
                    parsed.host, status_code
                ));
            }

            let mut content_len_raw: u32 = 0;
            let mut content_len_sz: u32 = std::mem::size_of::<u32>() as u32;
            let total_expected = if WinHttpQueryHeaders(
                h_req,
                WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                (&mut content_len_raw as *mut u32) as *mut c_void,
                &mut content_len_sz,
                std::ptr::null_mut(),
            ) != 0
                && content_len_raw > 0
            {
                Some(u64::from(content_len_raw))
            } else {
                None
            };

            let mut total: usize = 0;
            let mut buf = vec![0u8; 64 * 1024];
            let mut last_report = Instant::now()
                .checked_sub(Duration::from_secs(1))
                .unwrap_or_else(Instant::now);
            loop {
                let mut avail: u32 = 0;
                if WinHttpQueryDataAvailable(h_req, &mut avail) == 0 {
                    return Err(format!(
                        "Ошибка чтения потока данных (WinHTTP код {})",
                        GetLastError()
                    ));
                }
                if avail == 0 {
                    break;
                }
                let to_read = (avail as usize).min(buf.len());
                let mut read: u32 = 0;
                if WinHttpReadData(
                    h_req,
                    buf.as_mut_ptr() as *mut c_void,
                    to_read as u32,
                    &mut read,
                ) == 0
                {
                    return Err(format!(
                        "Ошибка чтения ответа от {} (WinHTTP код {})",
                        parsed.host,
                        GetLastError()
                    ));
                }
                if read == 0 {
                    break;
                }
                total = total.saturating_add(read as usize);
                if total > max_bytes {
                    return Err(format!(
                        "Превышен допустимый размер ответа ({} МБ)",
                        max_bytes / (1024 * 1024)
                    ));
                }
                sink.write_all(&buf[..read as usize])
                    .map_err(|e| format!("Ошибка записи скачанных данных: {e}"))?;
                if last_report.elapsed() >= Duration::from_millis(200) {
                    on_progress(total as u64, total_expected);
                    last_report = Instant::now();
                }
            }
            if total > 0 {
                on_progress(total as u64, total_expected);
            }

            Ok(total as u64)
        }
    }

    pub fn stream_https_get<
        S: Write,
        R: FnMut(&mut S) -> Result<(), String>,
        P: FnMut(u64, Option<u64>),
    >(
        url: &str,
        accept: Option<&str>,
        max_bytes: usize,
        timeouts: HttpTimeouts,
        sink: &mut S,
        mut reset_sink: R,
        mut on_progress: P,
    ) -> Result<u64, String> {
        let parsed = parse_https_url(url)?;
        let proxy_cfg = detect_env_proxy();
        if let Some(ref cfg) = proxy_cfg {
            return stream_https_get_once(
                &parsed,
                accept,
                max_bytes,
                timeouts,
                ProxyMode::Named(cfg.as_str()),
                sink,
                &mut on_progress,
            );
        }
        // Try direct NO_PROXY first to avoid Windows WPAD auto-proxy discovery hangs on LANs;
        // only fall back to AUTOMATIC_PROXY if direct connection fails.
        match stream_https_get_once(
            &parsed,
            accept,
            max_bytes,
            timeouts,
            ProxyMode::Direct,
            sink,
            &mut on_progress,
        ) {
            Ok(n) => Ok(n),
            Err(first_err) => {
                reset_sink(sink)?;
                stream_https_get_once(
                    &parsed,
                    accept,
                    max_bytes,
                    timeouts,
                    ProxyMode::Auto,
                    sink,
                    &mut on_progress,
                )
                .map_err(|_| first_err)
            }
        }
    }
}

/// Downloads an HTTPS response body into memory using native Windows WinHTTP.
pub fn https_get_bytes(
    url: &str,
    max_bytes: usize,
    accept: Option<&str>,
) -> Result<Vec<u8>, String> {
    #[cfg(windows)]
    {
        let mut out = Vec::new();
        win::stream_https_get(
            url,
            accept,
            max_bytes,
            TIMEOUTS_METADATA,
            &mut out,
            |buf| {
                buf.clear();
                Ok(())
            },
            |_, _| {},
        )?;
        Ok(out)
    }
    #[cfg(not(windows))]
    {
        let _ = (url, max_bytes, accept);
        Err("Встроенный WinHTTP-клиент поддерживается только на Windows".to_string())
    }
}

/// Streams an HTTPS download directly to `dst` on disk and reports progress (`bytes_read`, `total_bytes`).
pub fn https_download_to_file_with_progress<F: FnMut(u64, Option<u64>)>(
    url: &str,
    dst: &Path,
    max_bytes: usize,
    on_progress: F,
) -> Result<u64, String> {
    #[cfg(windows)]
    {
        let mut file = File::create(dst)
            .map_err(|e| format!("Не удалось создать файл {}: {e}", dst.display()))?;
        let res = win::stream_https_get(
            url,
            None,
            max_bytes,
            TIMEOUTS_DOWNLOAD,
            &mut file,
            |f| {
                f.set_len(0)
                    .and_then(|_| f.seek(SeekFrom::Start(0)))
                    .map_err(|e| format!("Ошибка сброса файла загрузки: {e}"))?;
                Ok(())
            },
            on_progress,
        );
        if res.is_err() {
            drop(file);
            let _ = std::fs::remove_file(dst);
        }
        res
    }
    #[cfg(not(windows))]
    {
        let _ = (url, dst, max_bytes, on_progress);
        Err("Встроенный WinHTTP-клиент поддерживается только на Windows".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_https_url_components_safely() {
        let p = parse_https_url("https://api.github.com/repos/Detanup01/gbe_fork/releases/latest")
            .unwrap();
        assert_eq!(p.host, "api.github.com");
        assert_eq!(p.port, 443);
        assert_eq!(
            p.path_and_query,
            "/repos/Detanup01/gbe_fork/releases/latest"
        );

        let custom = parse_https_url("https://objects.githubusercontent.com:8443/a/b?x=1").unwrap();
        assert_eq!(custom.host, "objects.githubusercontent.com");
        assert_eq!(custom.port, 8443);
        assert_eq!(custom.path_and_query, "/a/b?x=1");

        assert!(parse_https_url("http://github.com/foo").is_err());
        assert!(parse_https_url("https://github.com@evil.com/foo").is_err());
        assert!(parse_https_url("https://github.com/bad url").is_err());
    }
}
