//! 跨平台规范键盘映射表（统一以 USB HID Usage Page 0x07 作为网络线协议 `scancode`）。
//! - macOS 控制端：`CGKeyCode` -> USB HID；macOS 被控端：USB HID -> `CGKeyCode`；
//! - Windows 控制端：Win32 `VK_*` -> USB HID；Windows 被控端：USB HID -> `(VK, hardware_scancode, extended)`；
//! - 从而保证 macOS ↔ Windows 双向键盘与快捷键互通，且同平台往返完全一致。

/// Windows 键码目标描述（供 `SendInput` 的 `KEYBDINPUT` 使用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WinKeySpec {
    pub vk: u16,
    pub scan: u16,
    pub extended: bool,
}

/// 映射条目：(usb_hid, mac_cgkeycode, win_vk, win_scan, win_extended)
const KEYMAP_TABLE: &[(u32, u16, u16, u16, bool)] = &[
    // 字母 A-Z (HID 0x04..=0x1D)
    (0x04, 0x00, 0x41, 0x1E, false), // A
    (0x05, 0x0B, 0x42, 0x30, false), // B
    (0x06, 0x08, 0x43, 0x2E, false), // C
    (0x07, 0x02, 0x44, 0x20, false), // D
    (0x08, 0x0E, 0x45, 0x12, false), // E
    (0x09, 0x03, 0x46, 0x21, false), // F
    (0x0A, 0x05, 0x47, 0x22, false), // G
    (0x0B, 0x04, 0x48, 0x23, false), // H
    (0x0C, 0x22, 0x49, 0x17, false), // I
    (0x0D, 0x26, 0x4A, 0x24, false), // J
    (0x0E, 0x28, 0x4B, 0x25, false), // K
    (0x0F, 0x25, 0x4C, 0x26, false), // L
    (0x10, 0x2E, 0x4D, 0x32, false), // M
    (0x11, 0x2D, 0x4E, 0x31, false), // N
    (0x12, 0x1F, 0x4F, 0x18, false), // O
    (0x13, 0x23, 0x50, 0x19, false), // P
    (0x14, 0x0C, 0x51, 0x10, false), // Q
    (0x15, 0x0F, 0x52, 0x13, false), // R
    (0x16, 0x01, 0x53, 0x1F, false), // S
    (0x17, 0x11, 0x54, 0x14, false), // T
    (0x18, 0x20, 0x55, 0x16, false), // U
    (0x19, 0x09, 0x56, 0x2F, false), // V
    (0x1A, 0x0D, 0x57, 0x11, false), // W
    (0x1B, 0x07, 0x58, 0x2D, false), // X
    (0x1C, 0x10, 0x59, 0x15, false), // Y
    (0x1D, 0x06, 0x5A, 0x2C, false), // Z
    // 数字 1-9, 0 (HID 0x1E..=0x27)
    (0x1E, 0x12, 0x31, 0x02, false), // 1
    (0x1F, 0x13, 0x32, 0x03, false), // 2
    (0x20, 0x14, 0x33, 0x04, false), // 3
    (0x21, 0x15, 0x34, 0x05, false), // 4
    (0x22, 0x17, 0x35, 0x06, false), // 5
    (0x23, 0x16, 0x36, 0x07, false), // 6
    (0x24, 0x1A, 0x37, 0x08, false), // 7
    (0x25, 0x1C, 0x38, 0x09, false), // 8
    (0x26, 0x19, 0x39, 0x0A, false), // 9
    (0x27, 0x1D, 0x30, 0x0B, false), // 0
    // 控制与符号键
    (0x28, 0x24, 0x0D, 0x1C, false), // Return / Enter
    (0x29, 0x35, 0x1B, 0x01, false), // Escape
    (0x2A, 0x33, 0x08, 0x0E, false), // Backspace
    (0x2B, 0x30, 0x09, 0x0F, false), // Tab
    (0x2C, 0x31, 0x20, 0x39, false), // Space
    (0x2D, 0x1B, 0xBD, 0x0C, false), // -
    (0x2E, 0x18, 0xBB, 0x0D, false), // =
    (0x2F, 0x21, 0xDB, 0x1A, false), // [
    (0x30, 0x1E, 0xDD, 0x1B, false), // ]
    (0x31, 0x2A, 0xDC, 0x2B, false), // \
    (0x33, 0x29, 0xBA, 0x27, false), // ;
    (0x34, 0x27, 0xDE, 0x28, false), // '
    (0x35, 0x32, 0xC0, 0x29, false), // `
    (0x36, 0x2B, 0xBC, 0x33, false), // ,
    (0x37, 0x2F, 0xBE, 0x34, false), // .
    (0x38, 0x2C, 0xBF, 0x35, false), // /
    (0x39, 0x39, 0x14, 0x3A, false), // CapsLock
    // 功能键 F1-F12
    (0x3A, 0x7A, 0x70, 0x3B, false), // F1
    (0x3B, 0x78, 0x71, 0x3C, false), // F2
    (0x3C, 0x63, 0x72, 0x3D, false), // F3
    (0x3D, 0x76, 0x73, 0x3E, false), // F4
    (0x3E, 0x60, 0x74, 0x3F, false), // F5
    (0x3F, 0x61, 0x75, 0x40, false), // F6
    (0x40, 0x62, 0x76, 0x41, false), // F7
    (0x41, 0x64, 0x77, 0x42, false), // F8
    (0x42, 0x65, 0x78, 0x43, false), // F9
    (0x43, 0x6D, 0x79, 0x44, false), // F10
    (0x44, 0x67, 0x7A, 0x57, false), // F11
    (0x45, 0x6F, 0x7B, 0x58, false), // F12
    // 导航与编辑键
    (0x49, 0x72, 0x2D, 0x52, true),  // Insert / Help
    (0x4A, 0x73, 0x24, 0x47, true),  // Home
    (0x4B, 0x74, 0x21, 0x49, true),  // PageUp
    (0x4C, 0x75, 0x2E, 0x53, true),  // Delete (Forward)
    (0x4D, 0x77, 0x23, 0x4F, true),  // End
    (0x4E, 0x79, 0x22, 0x51, true),  // PageDown
    (0x4F, 0x7C, 0x27, 0x4D, true),  // RightArrow
    (0x50, 0x7B, 0x25, 0x4B, true),  // LeftArrow
    (0x51, 0x7D, 0x28, 0x50, true),  // DownArrow
    (0x52, 0x7E, 0x26, 0x48, true),  // UpArrow
    // 修饰键 (HID 0xE0..=0xE7)
    (0xE0, 0x3B, 0xA2, 0x1D, false), // Left Control
    (0xE1, 0x38, 0xA0, 0x2A, false), // Left Shift
    (0xE2, 0x3A, 0xA4, 0x38, false), // Left Alt / Option
    (0xE3, 0x37, 0x5B, 0x5B, true),  // Left GUI / Cmd / LWin
    (0xE4, 0x3E, 0xA3, 0x1D, true),  // Right Control
    (0xE5, 0x3C, 0xA1, 0x36, false), // Right Shift
    (0xE6, 0x3D, 0xA5, 0x38, true),  // Right Alt / Option
    (0xE7, 0x36, 0x5C, 0x5C, true),  // Right GUI / Cmd / RWin
];

/// macOS `CGKeyCode` -> 规范 USB HID Usage ID（Page 0x07）。
pub fn macos_keycode_to_hid(mac_code: u16) -> Option<u32> {
    KEYMAP_TABLE
        .iter()
        .find(|&&(_, mc, _, _, _)| mc == mac_code)
        .map(|&(hid, _, _, _, _)| hid)
}

/// 规范 USB HID Usage ID -> macOS `CGKeyCode`。
pub fn hid_to_macos_keycode(hid: u32) -> Option<u16> {
    KEYMAP_TABLE
        .iter()
        .find(|&&(h, _, _, _, _)| h == hid)
        .map(|&(_, mc, _, _, _)| mc)
}

/// Windows 虚拟键码 (`VK_*`) -> 规范 USB HID Usage ID（同时兼容通用 `VK_SHIFT`/`VK_CONTROL`/`VK_MENU`）。
pub fn win_vk_to_hid(vk: u16, extended: bool) -> Option<u32> {
    // 归一化通用修饰键（WM_KEYDOWN 常报 VK_CONTROL=0x11 / VK_SHIFT=0x10 / VK_MENU=0x12）
    let norm_vk = match (vk, extended) {
        (0x10, false) => 0xA0, // VK_LSHIFT
        (0x10, true) => 0xA1,  // VK_RSHIFT
        (0x11, false) => 0xA2, // VK_LCONTROL
        (0x11, true) => 0xA3,  // VK_RCONTROL
        (0x12, false) => 0xA4, // VK_LMENU
        (0x12, true) => 0xA5,  // VK_RMENU
        _ => vk,
    };
    KEYMAP_TABLE
        .iter()
        .find(|&&(_, _, wvk, _, _)| wvk == norm_vk)
        .map(|&(hid, _, _, _, _)| hid)
}

/// 规范 USB HID Usage ID -> Windows `WinKeySpec` (`VK` + Hardware ScanCode + Extended)。
pub fn hid_to_win_key(hid: u32) -> Option<WinKeySpec> {
    KEYMAP_TABLE
        .iter()
        .find(|&&(h, _, _, _, _)| h == hid)
        .map(|&(_, _, vk, scan, extended)| WinKeySpec { vk, scan, extended })
}

/// 浏览器 W3C `KeyboardEvent.code`（如 `"KeyA"`, `"Enter"`, `"MetaLeft"`）-> 规范 USB HID Usage ID。
/// 供 Web Viewer 经 WebRTC DataChannel 跨平台控制 macOS / Windows 被控端。
pub fn dom_code_to_hid(code: &str) -> Option<u32> {
    let hid = match code {
        "KeyA" => 0x04,
        "KeyB" => 0x05,
        "KeyC" => 0x06,
        "KeyD" => 0x07,
        "KeyE" => 0x08,
        "KeyF" => 0x09,
        "KeyG" => 0x0A,
        "KeyH" => 0x0B,
        "KeyI" => 0x0C,
        "KeyJ" => 0x0D,
        "KeyK" => 0x0E,
        "KeyL" => 0x0F,
        "KeyM" => 0x10,
        "KeyN" => 0x11,
        "KeyO" => 0x12,
        "KeyP" => 0x13,
        "KeyQ" => 0x14,
        "KeyR" => 0x15,
        "KeyS" => 0x16,
        "KeyT" => 0x17,
        "KeyU" => 0x18,
        "KeyV" => 0x19,
        "KeyW" => 0x1A,
        "KeyX" => 0x1B,
        "KeyY" => 0x1C,
        "KeyZ" => 0x1D,
        "Digit1" => 0x1E,
        "Digit2" => 0x1F,
        "Digit3" => 0x20,
        "Digit4" => 0x21,
        "Digit5" => 0x22,
        "Digit6" => 0x23,
        "Digit7" => 0x24,
        "Digit8" => 0x25,
        "Digit9" => 0x26,
        "Digit0" => 0x27,
        "Enter" | "NumpadEnter" => 0x28,
        "Escape" => 0x29,
        "Backspace" => 0x2A,
        "Tab" => 0x2B,
        "Space" => 0x2C,
        "Minus" => 0x2D,
        "Equal" => 0x2E,
        "BracketLeft" => 0x2F,
        "BracketRight" => 0x30,
        "Backslash" => 0x31,
        "Semicolon" => 0x33,
        "Quote" => 0x34,
        "Backquote" => 0x35,
        "Comma" => 0x36,
        "Period" => 0x37,
        "Slash" => 0x38,
        "CapsLock" => 0x39,
        "F1" => 0x3A,
        "F2" => 0x3B,
        "F3" => 0x3C,
        "F4" => 0x3D,
        "F5" => 0x3E,
        "F6" => 0x3F,
        "F7" => 0x40,
        "F8" => 0x41,
        "F9" => 0x42,
        "F10" => 0x43,
        "F11" => 0x44,
        "F12" => 0x45,
        "Insert" => 0x49,
        "Home" => 0x4A,
        "PageUp" => 0x4B,
        "Delete" => 0x4C,
        "End" => 0x4D,
        "PageDown" => 0x4E,
        "ArrowRight" => 0x4F,
        "ArrowLeft" => 0x50,
        "ArrowDown" => 0x51,
        "ArrowUp" => 0x52,
        "ControlLeft" => 0xE0,
        "ShiftLeft" => 0xE1,
        "AltLeft" => 0xE2,
        "MetaLeft" => 0xE3,
        "ControlRight" => 0xE4,
        "ShiftRight" => 0xE5,
        "AltRight" => 0xE6,
        "MetaRight" => 0xE7,
        _ => return None,
    };
    Some(hid)
}

/// Android `android.view.KeyEvent.KEYCODE_*` -> 规范 USB HID Usage ID（Page 0x07）。
pub fn android_keycode_to_hid(keycode: i32) -> Option<u32> {
    let hid = match keycode {
        // A-Z: KEYCODE_A(29)..=KEYCODE_Z(54)
        29..=54 => 0x04 + (keycode - 29) as u32,
        // 1-9: KEYCODE_1(8)..=KEYCODE_9(16), 0: KEYCODE_0(7)
        8..=16 => 0x1E + (keycode - 8) as u32,
        7 => 0x27,
        // Enter, Escape, Backspace(DEL), Tab, Space
        66 | 160 => 0x28,
        111 => 0x29,
        67 => 0x2A,
        61 => 0x2B,
        62 => 0x2C,
        // 符号键
        69 => 0x2D, // -
        70 => 0x2E, // =
        71 => 0x2F, // [
        72 => 0x30, // ]
        73 => 0x31, // \
        74 => 0x33, // ;
        75 => 0x34, // '
        68 => 0x35, // `
        55 => 0x36, // ,
        56 => 0x37, // .
        76 => 0x38, // /
        115 => 0x39, // CapsLock
        // F1-F12: KEYCODE_F1(131)..=KEYCODE_F12(142)
        131..=142 => 0x3A + (keycode - 131) as u32,
        // 导航与编辑
        124 => 0x49, // Insert
        122 => 0x4A, // Home
        92 => 0x4B,  // PageUp
        112 => 0x4C, // ForwardDelete
        123 => 0x4D, // End
        93 => 0x4E,  // PageDown
        22 => 0x4F,  // DPAD_RIGHT
        21 => 0x50,  // DPAD_LEFT
        20 => 0x51,  // DPAD_DOWN
        19 => 0x52,  // DPAD_UP
        // 修饰键
        113 => 0xE0, // CTRL_LEFT
        59 => 0xE1,  // SHIFT_LEFT
        57 => 0xE2,  // ALT_LEFT
        117 => 0xE3, // META_LEFT
        114 => 0xE4, // CTRL_RIGHT
        60 => 0xE5,  // SHIFT_RIGHT
        58 => 0xE6,  // ALT_RIGHT
        118 => 0xE7, // META_RIGHT
        _ => return None,
    };
    Some(hid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_macos_and_windows_via_usb_hid() {
        for &(hid, mac, vk, _, _) in KEYMAP_TABLE {
            assert_eq!(macos_keycode_to_hid(mac), Some(hid), "mac 0x{mac:x}");
            assert_eq!(hid_to_macos_keycode(hid), Some(mac), "hid 0x{hid:x}");
            let win = hid_to_win_key(hid).expect("win spec");
            assert_eq!(win.vk, vk);
            assert_eq!(win_vk_to_hid(vk, win.extended), Some(hid), "vk 0x{vk:x}");
        }
        // 通用修饰键映射
        assert_eq!(win_vk_to_hid(0x11, false), Some(0xE0)); // VK_CONTROL -> LCtrl
        assert_eq!(win_vk_to_hid(0x10, false), Some(0xE1)); // VK_SHIFT -> LShift
        // Web W3C KeyboardEvent.code 映射
        assert_eq!(dom_code_to_hid("KeyA"), Some(0x04));
        assert_eq!(dom_code_to_hid("Enter"), Some(0x28));
        assert_eq!(dom_code_to_hid("MetaLeft"), Some(0xE3));
        assert_eq!(dom_code_to_hid("ControlRight"), Some(0xE4));
        // Android KeyEvent.KEYCODE_* 映射
        assert_eq!(android_keycode_to_hid(29), Some(0x04)); // KEYCODE_A
        assert_eq!(android_keycode_to_hid(66), Some(0x28)); // KEYCODE_ENTER
        assert_eq!(android_keycode_to_hid(113), Some(0xE0)); // KEYCODE_CTRL_LEFT
    }
}
