//! Windows 隐私感知双向剪贴板同步：
//! - 严格检查 `ExcludeClipboardContentFromMonitorProcessing`、`CanIncludeInClipboardHistory`
//!   与 `Clipboard Viewer Ignore` 隐私格式，命中即静默跳过，绝不泄露密码管理器内容；
//! - 内置 64 KiB 文本上限与写入序列号/内容去重防回环风暴。

use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_core::PCWSTR;

const CF_UNICODETEXT_ID: u32 = 13;
const MAX_INLINE_TEXT_BYTES: usize = 64 * 1024;

#[derive(Default)]
struct EchoState {
    last_remote_seq: Option<u32>,
    last_remote_text: Option<String>,
}

pub struct WinClipboardSync {
    running: Arc<AtomicBool>,
    echo: Arc<Mutex<EchoState>>,
    thread: Option<JoinHandle<()>>,
}

impl Default for WinClipboardSync {
    fn default() -> Self {
        Self::new()
    }
}

impl WinClipboardSync {
    pub fn new() -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            echo: Arc::new(Mutex::new(EchoState::default())),
            thread: None,
        }
    }

    /// 启动 200ms 轮询监听（仅在 `GetClipboardSequenceNumber()` 变化时读取，低 CPU 占用）。
    pub fn start<F>(&mut self, on_local_text: F)
    where
        F: Fn(String) + Send + Sync + 'static,
    {
        self.stop();
        self.running.store(true, Ordering::SeqCst);
        let running = Arc::clone(&self.running);
        let echo = Arc::clone(&self.echo);
        let cb = Arc::new(on_local_text);

        self.thread = Some(thread::spawn(move || {
            let fmt_exclude = register_format("ExcludeClipboardContentFromMonitorProcessing");
            let fmt_history = register_format("CanIncludeInClipboardHistory");
            let fmt_ignore = register_format("Clipboard Viewer Ignore");

            let mut last_seq = unsafe { GetClipboardSequenceNumber() };

            while running.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(200));
                let cur_seq = unsafe { GetClipboardSequenceNumber() };
                if cur_seq == last_seq {
                    continue;
                }
                last_seq = cur_seq;

                // 隐私保护格式检测：一旦命中（如 1Password / Bitwarden / KeePass），静默跳过！
                if is_privacy_flagged(fmt_exclude, fmt_history, fmt_ignore) {
                    continue;
                }

                // 回环序列号抑制
                {
                    let guard = echo.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.last_remote_seq == Some(cur_seq) {
                        continue;
                    }
                }

                if let Some(text) = read_clipboard_text() {
                    if text.is_empty() || text.len() > MAX_INLINE_TEXT_BYTES {
                        continue;
                    }
                    let is_echo = {
                        let guard = echo.lock().unwrap_or_else(|e| e.into_inner());
                        guard.last_remote_text.as_deref() == Some(text.as_str())
                    };
                    if !is_echo {
                        cb(text);
                    }
                }
            }
        }));
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }

    /// 将来自远端的文本写入本机剪贴板，并登记序列号防止回环。
    pub fn apply_remote_text(&self, text: &str) {
        if write_clipboard_text(text) {
            let seq = unsafe { GetClipboardSequenceNumber() };
            let mut guard = self.echo.lock().unwrap_or_else(|e| e.into_inner());
            guard.last_remote_seq = Some(seq);
            guard.last_remote_text = Some(text.to_string());
        }
    }
}

impl Drop for WinClipboardSync {
    fn drop(&mut self) {
        self.stop();
    }
}

fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn register_format(name: &str) -> u32 {
    let wide = to_wide_z(name);
    unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) }
}

fn is_privacy_flagged(fmt_exclude: u32, fmt_history: u32, fmt_ignore: u32) -> bool {
    unsafe {
        if fmt_exclude != 0 && IsClipboardFormatAvailable(fmt_exclude).is_ok() {
            return true;
        }
        if fmt_ignore != 0 && IsClipboardFormatAvailable(fmt_ignore).is_ok() {
            return true;
        }
        // `CanIncludeInClipboardHistory` 存在且 DWORD == 0 时表示禁止历史与同步
        if fmt_history != 0
            && IsClipboardFormatAvailable(fmt_history).is_ok()
            && OpenClipboard(None).is_ok()
        {
            let mut blocked = false;
            if let Ok(h) = GetClipboardData(fmt_history) {
                let hglobal = HGLOBAL(h.0);
                let ptr = GlobalLock(hglobal) as *const u32;
                if !ptr.is_null() {
                    blocked = *ptr == 0;
                    let _ = GlobalUnlock(hglobal);
                }
            }
            let _ = CloseClipboard();
            if blocked {
                return true;
            }
        }
    }
    false
}

pub fn read_clipboard_text() -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT_ID).is_err() {
            return None;
        }
        if OpenClipboard(None).is_err() {
            return None;
        }
        let result = (|| {
            let h = GetClipboardData(CF_UNICODETEXT_ID).ok()?;
            let hglobal = HGLOBAL(h.0);
            let ptr = GlobalLock(hglobal) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while len < MAX_INLINE_TEXT_BYTES && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(hglobal);
            Some(text)
        })();
        let _ = CloseClipboard();
        result
    }
}

pub fn write_clipboard_text(text: &str) -> bool {
    let wide = to_wide_z(text);
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let ok = (|| -> bool {
            if EmptyClipboard().is_err() {
                return false;
            }
            let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) else {
                return false;
            };
            let dst = GlobalLock(hmem) as *mut u16;
            if dst.is_null() {
                return false;
            }
            ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
            let _ = GlobalUnlock(hmem);
            SetClipboardData(CF_UNICODETEXT_ID, Some(HANDLE(hmem.0))).is_ok()
        })();
        let _ = CloseClipboard();
        ok
    }
}
