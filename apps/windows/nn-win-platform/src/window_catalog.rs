//! Windows 窗口目录枚举（DWM 真实可视边框剔除阴影、DPI、最小化、`WDA_EXCLUDEFROMCAPTURE` 受保护内容检测）、
//! 焦点跟随置顶与 `SetWindowPos` 尺寸调整。

use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetForegroundWindow, GetWindow, GetWindowDisplayAffinity,
    GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, SetForegroundWindow, SetWindowPos, ShowWindow, GWL_EXSTYLE,
    GW_OWNER, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SW_RESTORE, WDA_EXCLUDEFROMCAPTURE,
    WDA_MONITOR, WS_EX_TOOLWINDOW,
};
use windows_core::BOOL;

use crate::types::{WinInsets, WinRect, WinWindowInfo};

/// Revalidate the identity immediately before reacquiring or addressing an HWND.
pub fn matches_capture_window(hwnd_raw: u64, expected_pid: u32) -> bool {
    let hwnd = HWND(hwnd_raw as usize as *mut c_void);
    let mut pid = 0;
    let mut affinity = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid)) != 0
            && pid == expected_pid
            && pid != 0
            && IsWindowVisible(hwnd).as_bool()
            && !IsIconic(hwnd).as_bool()
            && !(GetWindowDisplayAffinity(hwnd, &mut affinity).is_ok()
                && (affinity == WDA_EXCLUDEFROMCAPTURE.0 || affinity == WDA_MONITOR.0))
    }
}

struct EnumCtx {
    self_pid: u32,
    windows: Vec<WinWindowInfo>,
}

/// 枚举当前桌面上可共享的顶层应用窗口，自动剔除隐形/Cloaked/ToolWindow 与自身进程窗口，
/// 并精确计算 DWM 不可见边框内边距与 `WDA_EXCLUDEFROMCAPTURE` 受保护标记。
pub fn enumerate_shareable_windows() -> Vec<WinWindowInfo> {
    let self_pid = std::process::id();
    let mut ctx = EnumCtx {
        self_pid,
        windows: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_window_proc),
            LPARAM(&mut ctx as *mut EnumCtx as isize),
        );
    }
    ctx.windows
}

unsafe extern "system" fn enum_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumCtx);

    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }

    // 跳过 ToolWindow（浮动小工具条/隐藏宿主）
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return BOOL(1);
    }

    // 跳过 UWP 挂起/虚拟桌面隐藏的 Cloaked 窗口
    let mut cloaked: u32 = 0;
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut c_void,
        size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked != 0
    {
        return BOOL(1);
    }

    let mut pid: u32 = 0;
    let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 || pid == ctx.self_pid {
        return BOOL(1);
    }

    let title_len = GetWindowTextLengthW(hwnd);
    if title_len <= 0 {
        return BOOL(1);
    }
    let mut buf = vec![0u16; (title_len as usize) + 1];
    let written = GetWindowTextW(hwnd, &mut buf);
    if written <= 0 {
        return BOOL(1);
    }
    let title = String::from_utf16_lossy(&buf[..written as usize])
        .trim()
        .to_string();
    if title.is_empty() {
        return BOOL(1);
    }

    let mut win_rect = RECT::default();
    if GetWindowRect(hwnd, &mut win_rect).is_err() {
        return BOOL(1);
    }

    let mut ext_rect = win_rect;
    let _ = DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        &mut ext_rect as *mut RECT as *mut c_void,
        size_of::<RECT>() as u32,
    );

    let w = (ext_rect.right - ext_rect.left).max(0) as u32;
    let h = (ext_rect.bottom - ext_rect.top).max(0) as u32;
    if w < 80 || h < 60 {
        return BOOL(1);
    }

    let insets = WinInsets {
        left: (ext_rect.left - win_rect.left).clamp(0, u16::MAX as i32) as u16,
        top: (ext_rect.top - win_rect.top).clamp(0, u16::MAX as i32) as u16,
        right: (win_rect.right - ext_rect.right).clamp(0, u16::MAX as i32) as u16,
        bottom: (win_rect.bottom - ext_rect.bottom).clamp(0, u16::MAX as i32) as u16,
    };

    let dpi = GetDpiForWindow(hwnd);
    let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };

    let minimized = IsIconic(hwnd).as_bool();

    let mut affinity: u32 = 0;
    let protected_content = GetWindowDisplayAffinity(hwnd, &mut affinity).is_ok()
        && (affinity == WDA_EXCLUDEFROMCAPTURE.0 || affinity == WDA_MONITOR.0);

    let owner = GetWindow(hwnd, GW_OWNER).ok().and_then(|o| {
        if o.0.is_null() {
            None
        } else {
            Some(o.0 as usize as u64)
        }
    });

    ctx.windows.push(WinWindowInfo {
        hwnd: hwnd.0 as usize as u64,
        owner_hwnd: owner,
        pid,
        title,
        rect: WinRect {
            x: ext_rect.left,
            y: ext_rect.top,
            width: w,
            height: h,
        },
        insets,
        scale,
        minimized,
        protected_content,
    });

    BOOL(1)
}

/// 查询窗口实时可视矩形（DWM 扩展边界，回退至 `GetWindowRect`）。
pub fn get_window_content_rect(hwnd_raw: u64) -> Option<WinRect> {
    let hwnd = HWND(hwnd_raw as usize as *mut c_void);
    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        let mut rect = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut RECT as *mut c_void,
            size_of::<RECT>() as u32,
        )
        .is_err()
            && GetWindowRect(hwnd, &mut rect).is_err()
        {
            return None;
        }
        let w = (rect.right - rect.left).max(1) as u32;
        let h = (rect.bottom - rect.top).max(1) as u32;
        Some(WinRect {
            x: rect.left,
            y: rect.top,
            width: w,
            height: h,
        })
    }
}

/// 焦点跟随激活目标窗口（严格遵循 v2 §3.5 交互边界，不做无焦点静默点按；
/// 当 Host 处于后台时通过短暂 `AttachThreadInput` 绕过 Windows 前台焦点锁，确保单窗口点击可靠置顶）。
pub fn focus_window(hwnd_raw: u64) {
    let hwnd = HWND(hwnd_raw as usize as *mut c_void);
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let fg = GetForegroundWindow();
        if fg == hwnd {
            return;
        }
        let _ = BringWindowToTop(hwnd);
        if SetForegroundWindow(hwnd).as_bool() || GetForegroundWindow() == hwnd {
            return;
        }
        let cur_tid = GetCurrentThreadId();
        let fg_tid = if !fg.0.is_null() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(hwnd, None);
        let attached_fg =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let attached_target = target_tid != 0
            && target_tid != cur_tid
            && target_tid != fg_tid
            && AttachThreadInput(cur_tid, target_tid, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached_target {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
    }
}

/// 按逻辑宽高调整目标窗口实际尺寸（自动换算该窗口 DPI 缩放并补齐 DWM 阴影内边距）。
pub fn resize_window(hwnd_raw: u64, logical_width: u32, logical_height: u32) -> Option<WinRect> {
    let hwnd = HWND(hwnd_raw as usize as *mut c_void);
    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };

        let mut win_rect = RECT::default();
        let mut ext_rect = RECT::default();
        let (pad_w, pad_h) = if GetWindowRect(hwnd, &mut win_rect).is_ok()
            && DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut ext_rect as *mut RECT as *mut c_void,
                size_of::<RECT>() as u32,
            )
            .is_ok()
        {
            let ww = (win_rect.right - win_rect.left).max(0);
            let wh = (win_rect.bottom - win_rect.top).max(0);
            let ew = (ext_rect.right - ext_rect.left).max(0);
            let eh = (ext_rect.bottom - ext_rect.top).max(0);
            ((ww - ew).max(0), (wh - eh).max(0))
        } else {
            (0, 0)
        };

        let target_w = ((logical_width as f32 * scale).round() as i32 + pad_w).max(160);
        let target_h = ((logical_height as f32 * scale).round() as i32 + pad_h).max(120);

        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            target_w,
            target_h,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    get_window_content_rect(hwnd_raw)
}
