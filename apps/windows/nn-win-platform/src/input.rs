//! Windows 输入注入器（基于 `SendInput`）：
//! - 正确处理多显示器虚拟桌面负坐标（`SM_XVIRTUALSCREEN` + `MOUSEEVENTF_VIRTUALDESK`）；
//! - 点击前执行焦点跟随置顶，杜绝穿透误点被遮挡窗口；
//! - 键盘使用规范硬件 ScanCode + Extended 位，中文/IME 文本通过 `KEYEVENTF_UNICODE` 精确上屏；
//! - 断连或撤权瞬间 100% 合成 `KEYEVENTF_KEYUP` 释放全部滞留按键。

use std::mem::size_of;

use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::autostart;
use crate::types::{WinHwKey, WinRect};
use crate::window_catalog;

/// 获取整个虚拟桌面矩形（支持主屏左侧/上方负坐标副屏）。
pub fn virtual_desktop_rect() -> WinRect {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as u32;
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as u32;
        WinRect {
            x,
            y,
            width: w,
            height: h,
        }
    }
}

/// 获取主显示器实时物理像素矩形（与 `CaptureTarget::PrimaryDisplay` 严格对齐，避免多屏偏移或改分辨率后坐标错位）。
pub fn primary_monitor_rect() -> WinRect {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            let rc = info.rcMonitor;
            let w = (rc.right - rc.left).max(1) as u32;
            let h = (rc.bottom - rc.top).max(1) as u32;
            return WinRect {
                x: rc.left,
                y: rc.top,
                width: w,
                height: h,
            };
        }
    }
    virtual_desktop_rect()
}

/// 将屏幕像素坐标转换为 `SendInput` `MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_ABSOLUTE` 的 `[0..65535]` 归一化坐标。
fn pixel_to_virtual_abs(px: f64, py: f64) -> (i32, i32) {
    let vd = virtual_desktop_rect();
    let w = (vd.width.saturating_sub(1)).max(1) as f64;
    let h = (vd.height.saturating_sub(1)).max(1) as f64;
    let nx = (((px - vd.x as f64) * 65535.0) / w)
        .round()
        .clamp(0.0, 65535.0) as i32;
    let ny = (((py - vd.y as f64) * 65535.0) / h)
        .round()
        .clamp(0.0, 65535.0) as i32;
    (nx, ny)
}

fn mouse_input(abs_x: i32, abs_y: i32, flags: MOUSE_EVENT_FLAGS, mouse_data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: abs_x,
                dy: abs_y,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_inputs(inputs: &[INPUT]) -> bool {
    if inputs.is_empty() {
        return true;
    }
    autostart::sync_thread_to_active_input_desktop();
    unsafe { SendInput(inputs, size_of::<INPUT>() as i32) as usize == inputs.len() }
}

fn resolve_screen_xy(target_rect: WinRect, norm_x: f32, norm_y: f32) -> (i32, i32) {
    let span_w = (target_rect.width.saturating_sub(1)).max(1) as f64;
    let span_h = (target_rect.height.saturating_sub(1)).max(1) as f64;
    let px = target_rect.x as f64 + (norm_x.clamp(0.0, 1.0) as f64) * span_w;
    let py = target_rect.y as f64 + (norm_y.clamp(0.0, 1.0) as f64) * span_h;
    pixel_to_virtual_abs(px, py)
}

pub fn inject_mouse_move(target_rect: WinRect, norm_x: f32, norm_y: f32) -> bool {
    let (ax, ay) = resolve_screen_xy(target_rect, norm_x, norm_y);
    send_inputs(&[mouse_input(
        ax,
        ay,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        0,
    )])
}

pub fn inject_mouse_button(
    target_rect: WinRect,
    target_hwnd: Option<u64>,
    button: u8,
    down: bool,
    norm_x: f32,
    norm_y: f32,
) -> bool {
    if down {
        if let Some(hwnd) = target_hwnd {
            window_catalog::focus_window(hwnd);
        }
    }
    let (ax, ay) = resolve_screen_xy(target_rect, norm_x, norm_y);
    let btn_flag = match (button, down) {
        (2, true) => MOUSEEVENTF_RIGHTDOWN,
        (2, false) => MOUSEEVENTF_RIGHTUP,
        (3, true) => MOUSEEVENTF_MIDDLEDOWN,
        (3, false) => MOUSEEVENTF_MIDDLEUP,
        (_, true) => MOUSEEVENTF_LEFTDOWN,
        (_, false) => MOUSEEVENTF_LEFTUP,
    };
    // 原子双事件批次：先用 ABSOLUTE|VIRTUALDESK 移动光标刷新命中测试与悬停态，
    // 再紧接纯按键事件（不混入无 MOVE 时的 ABSOLUTE 标志），避免任务栏/UWP/虚拟显卡驱动忽略点击。
    send_inputs(&[
        mouse_input(
            ax,
            ay,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            0,
        ),
        mouse_input(0, 0, btn_flag, 0),
    ])
}

pub fn inject_scroll(
    target_rect: WinRect,
    delta_x: f32,
    delta_y: f32,
    norm_x: f32,
    norm_y: f32,
) -> bool {
    let (ax, ay) = resolve_screen_xy(target_rect, norm_x, norm_y);
    let mut ok = true;
    if delta_y.abs() > 0.01 {
        let wheel_y = (delta_y * 12.0).clamp(-3600.0, 3600.0) as i32 as u32;
        ok &= send_inputs(&[
            mouse_input(
                ax,
                ay,
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                0,
            ),
            mouse_input(0, 0, MOUSEEVENTF_WHEEL, wheel_y),
        ]);
    }
    if delta_x.abs() > 0.01 {
        let wheel_x = (delta_x * 12.0).clamp(-3600.0, 3600.0) as i32 as u32;
        ok &= send_inputs(&[
            mouse_input(
                ax,
                ay,
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                0,
            ),
            mouse_input(0, 0, MOUSEEVENTF_HWHEEL, wheel_x),
        ]);
    }
    ok
}

pub fn inject_key(key: WinHwKey, down: bool) -> bool {
    let mut flags = KEYEVENTF_SCANCODE;
    if key.extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(key.vk),
                wScan: key.scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    send_inputs(&[input])
}

/// 通过 `KEYEVENTF_UNICODE` 精确注入中文/Unicode 组合文本（规避跨系统键盘布局错乱）。
pub fn inject_ime_commit(utf8: &str) -> bool {
    let units: Vec<u16> = utf8.encode_utf16().collect();
    if units.is_empty() {
        return true;
    }
    let mut inputs = Vec::with_capacity(units.len() * 2);
    for code_unit in units {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: code_unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: code_unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    send_inputs(&inputs)
}

/// 断连/撤权/失焦时 100% 释放滞留按键。
pub fn release_keys(keys: &[WinHwKey]) {
    for &k in keys {
        let mut flags = KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP;
        if k.extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(k.vk),
                    wScan: k.scan,
                    dwFlags: KEYBD_EVENT_FLAGS(flags.0),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        unsafe {
            let _ = SendInput(&[input], size_of::<INPUT>() as i32);
        }
    }
}
