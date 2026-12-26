//! Windows 原生 WinHTTP HTTPS 客户端（零第三方 crate 依赖、零体积膨胀）：
//! - 直接复用系统 `winhttp.dll`，自动遵循 Windows 代理配置与系统受信任根证书库；
//! - 严格强制 HTTPS (`WINHTTP_FLAG_SECURE`)，支持自动跟随 GitHub Releases 302 跳转、流式写入磁盘与实时进度回调。

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};
use windows_core::PCWSTR;

struct HttpHandle(*mut c_void);

impl Drop for HttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 严格解析 `https://host[:port]/path`（拒绝明文 `http://` 与非法 URL）。
fn parse_https_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .ok_or_else(|| "仅允许安全的 HTTPS 更新地址".to_string())?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err("无效的 HTTPS 主机名".into());
    }
    let (host, port) = if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p
            .parse::<u16>()
            .map_err(|_| "无效的 HTTPS 端口".to_string())?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), 443)
    };
    Ok((host, port, path.to_string()))
}

fn open_https_request(
    url: &str,
    user_agent: &str,
    timeout_ms: i32,
) -> Result<(HttpHandle, HttpHandle, HttpHandle, u64), String> {
    let (host, port, path) = parse_https_url(url)?;
    let ua_w = to_wide_z(user_agent);
    let host_w = to_wide_z(&host);
    let verb_w = to_wide_z("GET");
    let path_w = to_wide_z(&path);

    unsafe {
        let h_session = WinHttpOpen(
            PCWSTR(ua_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if h_session.is_null() {
            return Err("WinHttpOpen 失败".into());
        }
        let session = HttpHandle(h_session);
        let _ = WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);

        let h_connect = WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), port, 0);
        if h_connect.is_null() {
            return Err(format!("WinHttpConnect 失败: {host}"));
        }
        let connect = HttpHandle(h_connect);

        let h_req = WinHttpOpenRequest(
            connect.0,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if h_req.is_null() {
            return Err("WinHttpOpenRequest 失败".into());
        }
        let request = HttpHandle(h_req);

        WinHttpSendRequest(request.0, None, None, 0, 0, 0)
            .map_err(|e| format!("WinHttpSendRequest 失败: {e}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| format!("WinHttpReceiveResponse 失败: {e}"))?;

        let mut status_code: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut c_void),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("查询 HTTP 状态码失败: {e}"))?;

        if !(200..300).contains(&status_code) {
            return Err(format!("HTTP 状态码异常: {status_code}"));
        }

        let mut content_len: u32 = 0;
        let mut cl_size = std::mem::size_of::<u32>() as u32;
        let total = if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut content_len as *mut u32 as *mut c_void),
            &mut cl_size,
            std::ptr::null_mut(),
        )
        .is_ok()
        {
            content_len as u64
        } else {
            0
        };

        Ok((session, connect, request, total))
    }
}

/// 通过 Windows 原生 WinHTTP 获取 HTTPS 文本（限制最大 4 MiB，防 OOM）。
pub fn http_get_text(url: &str, user_agent: &str, timeout_ms: i32) -> Result<String, String> {
    const MAX_BYTES: usize = 4 * 1024 * 1024;
    let (_s, _c, req, _) = open_https_request(url, user_agent, timeout_ms)?;
    let mut out = Vec::new();
    let mut chunk = [0u8; 16_384];
    loop {
        let mut avail: u32 = 0;
        unsafe {
            WinHttpQueryDataAvailable(req.0, &mut avail)
                .map_err(|e| format!("读取响应长度失败: {e}"))?;
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(chunk.len()) as u32;
        let mut read_n: u32 = 0;
        unsafe {
            WinHttpReadData(
                req.0,
                chunk.as_mut_ptr() as *mut c_void,
                to_read,
                &mut read_n,
            )
            .map_err(|e| format!("读取响应体失败: {e}"))?;
        }
        if read_n == 0 {
            break;
        }
        if out.len() + (read_n as usize) > MAX_BYTES {
            return Err("更新元数据响应超过安全体积上限".into());
        }
        out.extend_from_slice(&chunk[..read_n as usize]);
    }
    String::from_utf8(out).map_err(|e| format!("响应不是有效 UTF-8: {e}"))
}

/// 通过 Windows 原生 WinHTTP 流式下载更新安装包并实时上报下载进度。
pub fn http_download_file<F>(
    url: &str,
    user_agent: &str,
    dest: &Path,
    on_progress: F,
) -> Result<u64, String>
where
    F: Fn(u64, u64),
{
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let part = dest.with_extension("part");
    let (_s, _c, req, total) = open_https_request(url, user_agent, 30_000)?;
    let mut file = File::create(&part).map_err(|e| format!("创建临时下载文件失败: {e}"))?;
    let mut chunk = vec![0u8; 65_536];
    let mut downloaded: u64 = 0;

    loop {
        let mut avail: u32 = 0;
        unsafe {
            WinHttpQueryDataAvailable(req.0, &mut avail)
                .map_err(|e| format!("查询下载数据失败: {e}"))?;
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(chunk.len()) as u32;
        let mut read_n: u32 = 0;
        unsafe {
            WinHttpReadData(
                req.0,
                chunk.as_mut_ptr() as *mut c_void,
                to_read,
                &mut read_n,
            )
            .map_err(|e| format!("下载数据包失败: {e}"))?;
        }
        if read_n == 0 {
            break;
        }
        if let Err(e) = file.write_all(&chunk[..read_n as usize]) {
            let _ = fs::remove_file(&part);
            return Err(format!("写入安装包失败: {e}"));
        }
        downloaded += read_n as u64;
        on_progress(downloaded, total);
    }
    let _ = file.flush();
    drop(file);
    let _ = fs::remove_file(dest);
    fs::rename(&part, dest).map_err(|e| {
        let _ = fs::remove_file(&part);
        format!("保存安装包失败: {e}")
    })?;
    Ok(downloaded)
}
