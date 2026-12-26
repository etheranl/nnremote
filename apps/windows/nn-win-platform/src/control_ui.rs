//! 原生轻量级 Win32 控制中心窗口（零 WebView/Electron 依赖，秒开）：
//! - 原生 Windows 11 质感：自动跟随系统明暗（`DWMWA_USE_IMMERSIVE_DARK_MODE`）、Win11 圆角（`DWMWCP_ROUND`）
//!   与云母底层材质（`DWMSBT_MAINWINDOW` Mica，Win10 自动优雅回退纯色）；
//! - 极简双卡首屏（对齐 macOS 布局）：左「允许连接本机」（一键开关 + 居中锐利二维码 + 一键复制/换新码 + 仅查看 + 人话网络状态），
//!   右「连接到其他电脑」（连接码输入 + 一键粘贴 + 我连接过的电脑 + 远端窗口与文件传输）；
//! - 全部高级自定义（网络策略/自建中继/固定 UDP 端口、剪贴板/音频/断线重连/界面语言、开机自启/UAC 锁屏服务、
//!   本机 EndpointId 与可访问设备撤权）统一收进独立的原生「设置」窗口，做到开箱即用又不失专业控制力。

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMSBT_MAINWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, EndPaint, FillRect,
    GetStockObject, InvalidateRect, RoundRect, SelectObject, SetBkColor, SetBkMode, SetTextColor,
    BLACK_BRUSH, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, FF_SWISS,
    HBRUSH, HDC, HFONT, HGDIOBJ, HPEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
    WHITE_BRUSH,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, LoadCursorW, LoadIconW, PostMessageW, PostQuitMessage,
    RegisterClassW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowTextW,
    ShowWindow, TrackPopupMenu, TranslateMessage, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX,
    BS_PUSHBUTTON, CB_ADDSTRING, CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CBN_SELCHANGE,
    CBS_DROPDOWNLIST, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, EN_CHANGE,
    ES_AUTOHSCROLL, ES_READONLY, GWLP_USERDATA, HMENU, IDC_ARROW, LB_ADDSTRING, LB_GETCURSEL,
    LB_RESETCONTENT, LBS_NOTIFY, MF_SEPARATOR, MF_STRING, MSG, SW_HIDE, SW_RESTORE, SW_SHOW,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE,
    WM_CTLCOLORSTATIC, WM_DESTROY, WM_LBUTTONDBLCLK, WM_PAINT, WM_RBUTTONUP, WM_SETFONT,
    WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_OVERLAPPEDWINDOW, WS_SYSMENU, WS_TABSTOP,
    WS_VISIBLE, WS_VSCROLL,
};
use windows_core::PCWSTR;

use crate::autostart;
use crate::clipboard;
use crate::i18n::{self, WinLang, WinLangPref};
use crate::qr::QrMatrix;
use crate::types::{
    UiCommand, UiSnapshot, WinDisplayMode, WinPolicyKind, WinResolutionMode, WinStatsOverlayMode,
    WinViewScaleMode,
};

const WM_NN_REFRESH_UI: u32 = WM_APP + 50;
const WM_NN_TRAY_ICON: u32 = WM_APP + 51;
const WM_NN_LANG_CHANGED: u32 = WM_APP + 52;
const TRAY_ICON_ID: u32 = 1;

// 主窗口控件 ID
const ID_OPEN_SETTINGS_BTN: usize = 109;
const ID_UPDATE_ACTION_BTN: usize = 110;
const ID_OPEN_DOWNLOADS_BTN: usize = 312;

const ID_HOST_TOGGLE_BTN: usize = 201;
const ID_HOST_READONLY_CHECK: usize = 202;
const ID_HOST_REISSUE_BTN: usize = 203;
const ID_HOST_COPY_TICKET_BTN: usize = 204;
const ID_HOST_TICKET_EDIT: usize = 207;
const ID_HOST_KICK_PEER_BTN: usize = 208;

const ID_CTRL_TICKET_EDIT: usize = 301;
const ID_CTRL_CONNECT_BTN: usize = 302;
const ID_CTRL_DISCONNECT_BTN: usize = 303;
const ID_CTRL_SAVED_LIST: usize = 304;
const ID_CTRL_RECONNECT_BTN: usize = 305;
const ID_CTRL_PATH_LABEL: usize = 306;
const ID_CTRL_WIN_LIST: usize = 307;
const ID_CTRL_OPEN_WIN_BTN: usize = 308;
const ID_CTRL_OPEN_DISPLAY_BTN: usize = 309;
const ID_CTRL_REFRESH_WIN_BTN: usize = 310;
const ID_CTRL_SEND_FILE_BTN: usize = 311;
const ID_CTRL_PASTE_BTN: usize = 313;
const ID_CTRL_SCALE_COMBO: usize = 314;
const ID_CTRL_RES_COMBO: usize = 315;
const ID_STATUS_LABEL: usize = 401;

// 设置窗口控件 ID
const ID_SET_POLICY_COMBO: usize = 501;
const ID_SET_RELAY_EDIT: usize = 502;
const ID_SET_PORT_EDIT: usize = 503;
const ID_SET_CLIPBOARD_CHECK: usize = 504;
const ID_SET_AUDIO_CHECK: usize = 505;
const ID_SET_AUTO_RECONNECT_CHECK: usize = 506;
const ID_SET_LANG_COMBO: usize = 507;
const ID_SET_AUTOLOGIN_CHECK: usize = 508;
const ID_SET_UAC_SERVICE_BTN: usize = 509;
const ID_SET_HOST_ID_EDIT: usize = 510;
const ID_SET_HOST_AUTH_LIST: usize = 511;
const ID_SET_HOST_REVOKE_BTN: usize = 512;
const ID_SET_HOST_REFRESH_WIN_BTN: usize = 513;
const ID_SET_RES_MODE_COMBO: usize = 514;
const ID_SET_VIEW_MODE_COMBO: usize = 515;
const ID_SET_FPS_COMBO: usize = 516;
const ID_SET_BITRATE_COMBO: usize = 517;
const ID_SET_RESTORE_DISP_CHECK: usize = 518;
const ID_SET_HUD_MODE_COMBO: usize = 519;
const ID_SET_AUTO_UPDATE_CHECK: usize = 520;
const ID_SET_CHECK_UPDATE_BTN: usize = 521;

// 系统托盘菜单 ID
const ID_TRAY_OPEN: usize = 9001;
const ID_TRAY_COPY_TICKET: usize = 9002;
const ID_TRAY_QUIT: usize = 9003;

// 主窗口尺寸与双 Fluent 卡片几何常量
const MAIN_WIN_W: i32 = 916;
const MAIN_WIN_H: i32 = 626;
const LEFT_CARD: (i32, i32, i32, i32) = (20, 58, 444, 548);
const RIGHT_CARD: (i32, i32, i32, i32) = (460, 58, 884, 548);
const QR_BOX_X: i32 = 132;
const QR_BOX_Y: i32 = 166;
const QR_BOX_SIZE: i32 = 200;

const SETTINGS_WIN_W: i32 = 556;
const SETTINGS_WIN_H: i32 = 716;
const SET_CARD_NET: (i32, i32, i32, i32) = (18, 16, 522, 150);
const SET_CARD_EXP: (i32, i32, i32, i32) = (18, 164, 522, 456);
const SET_CARD_SEC: (i32, i32, i32, i32) = (18, 470, 522, 658);

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

struct FluentPalette {
    dark: bool,
    canvas_color: COLORREF,
    card_color: COLORREF,
    text_primary: COLORREF,
    text_muted: COLORREF,
    canvas_brush: HBRUSH,
    card_brush: HBRUSH,
    border_pen: HPEN,
}

impl FluentPalette {
    unsafe fn new(dark: bool) -> Self {
        let (canvas_color, card_color, border_color, text_primary, text_muted) = if dark {
            (
                rgb(32, 32, 34),    // Win11 Dark Mica fallback (#202022)
                rgb(43, 43, 46),    // Elevated Dark Fluent card (#2B2B2E)
                rgb(64, 64, 68),    // Subtle 1px dark border
                rgb(243, 243, 245), // Primary text
                rgb(166, 166, 174), // Muted secondary text
            )
        } else {
            (
                rgb(243, 243, 246), // Win11 Light neutral canvas (#F3F3F6)
                rgb(255, 255, 255), // Crisp elevated white card (#FFFFFF)
                rgb(226, 226, 232), // Subtle 1px light border
                rgb(28, 28, 30),    // Primary ink
                rgb(104, 104, 114), // Muted secondary ink
            )
        };
        Self {
            dark,
            canvas_color,
            card_color,
            text_primary,
            text_muted,
            canvas_brush: CreateSolidBrush(canvas_color),
            card_brush: CreateSolidBrush(card_color),
            border_pen: CreatePen(PS_SOLID, 1, border_color),
        }
    }

    unsafe fn dispose(&self) {
        if !self.canvas_brush.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(self.canvas_brush.0));
        }
        if !self.card_brush.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(self.card_brush.0));
        }
        if !self.border_pen.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(self.border_pen.0));
        }
    }
}

fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn is_windows_dark_mode() -> bool {
    let subkey = to_wide_z("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let value = to_wide_z("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut data_len = size_of::<u32>() as u32;
    let err = RegGetValueW(
        HKEY_CURRENT_USER,
        PCWSTR(subkey.as_ptr()),
        PCWSTR(value.as_ptr()),
        RRF_RT_REG_DWORD,
        None,
        Some(&mut data as *mut u32 as *mut c_void),
        Some(&mut data_len),
    );
    err.0 == 0 && data == 0
}

unsafe fn apply_win11_chrome(hwnd: HWND, dark: bool) {
    let dark_flag: u32 = if dark { 1 } else { 0 };
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        &dark_flag as *const u32 as *const c_void,
        size_of::<u32>() as u32,
    );
    let corner: i32 = DWMWCP_ROUND.0;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &corner as *const i32 as *const c_void,
        size_of::<i32>() as u32,
    );
    let mica: i32 = DWMSBT_MAINWINDOW.0;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_SYSTEMBACKDROP_TYPE,
        &mica as *const i32 as *const c_void,
        size_of::<i32>() as u32,
    );
}

unsafe fn create_ui_font(height: i32, weight: i32) -> HFONT {
    let font_name = to_wide_z("Segoe UI Variable Text");
    let f = CreateFontW(
        height,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
        PCWSTR(font_name.as_ptr()),
    );
    if !f.is_invalid() {
        return f;
    }
    let fallback = to_wide_z("Segoe UI");
    CreateFontW(
        height,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
        PCWSTR(fallback.as_ptr()),
    )
}

unsafe fn draw_fluent_card(hdc: HDC, rect: (i32, i32, i32, i32), pal: &FluentPalette) {
    let old_brush = SelectObject(hdc, HGDIOBJ(pal.card_brush.0));
    let old_pen = SelectObject(hdc, HGDIOBJ(pal.border_pen.0));
    let _ = RoundRect(hdc, rect.0, rect.1, rect.2, rect.3, 14, 14);
    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);
}

/// 主窗口与设置弹窗之间共享的偏好状态（线程/跨窗口安全，无别名可变借用）。
#[derive(Clone)]
struct SharedPrefs {
    policy: WinPolicyKind,
    relay_url: String,
    udp_port: u16,
    clipboard_sync: bool,
    audio_enabled: bool,
    auto_reconnect: bool,
    autologin: bool,
    resolution_mode: WinResolutionMode,
    restore_display_on_disconnect: bool,
    view_scale_mode: WinViewScaleMode,
    target_fps: u32,
    max_bitrate_mbps: u32,
    show_remote_cursor: bool,
    stats_overlay_mode: WinStatsOverlayMode,
    auto_check_updates: bool,
    lang_pref: WinLangPref,
    lang: WinLang,
}

impl SharedPrefs {
    fn hud_mode_index(&self) -> usize {
        match self.stats_overlay_mode {
            WinStatsOverlayMode::Off => 0,
            WinStatsOverlayMode::Compact => 1,
            WinStatsOverlayMode::Detailed => 2,
        }
    }
    fn res_mode_index(&self) -> usize {
        match self.resolution_mode {
            WinResolutionMode::KeepHost => 0,
            WinResolutionMode::MatchClient => 1,
            WinResolutionMode::Preset1080p => 2,
            WinResolutionMode::Preset1440p => 3,
            WinResolutionMode::Preset4k => 4,
        }
    }

    fn view_mode_index(&self) -> usize {
        match self.view_scale_mode {
            WinViewScaleMode::Fit => 0,
            WinViewScaleMode::Fill => 1,
            WinViewScaleMode::Original => 2,
        }
    }

    fn fps_index(&self) -> usize {
        match self.target_fps {
            30 => 0,
            120 => 2,
            _ => 1,
        }
    }

    fn bitrate_index(&self) -> usize {
        match self.max_bitrate_mbps {
            10 => 1,
            20 => 2,
            35 => 3,
            50 => 4,
            _ => 0,
        }
    }
    fn policy_index(&self) -> usize {
        match self.policy {
            WinPolicyKind::PublicP2P => 0,
            WinPolicyKind::LanAndTailnet => 1,
            WinPolicyKind::TailnetOnly => 2,
            WinPolicyKind::AllowSelfHostedWan => 3,
        }
    }

    fn policy_label_key(&self) -> &'static str {
        match self.policy {
            WinPolicyKind::PublicP2P => "policy.public_p2p",
            WinPolicyKind::LanAndTailnet => "policy.lan_tailnet",
            WinPolicyKind::TailnetOnly => "policy.tailnet",
            WinPolicyKind::AllowSelfHostedWan => "policy.wan",
        }
    }
}

/// 线程安全句柄，允许后台异步引擎随时推送最新 `UiSnapshot` 刷新控制中心。
#[derive(Clone)]
pub struct ControlUiHandle {
    hwnd_raw: Arc<Mutex<usize>>,
    snapshot: Arc<Mutex<UiSnapshot>>,
}

impl ControlUiHandle {
    pub fn update_snapshot(&self, snap: UiSnapshot) {
        *self.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = snap;
        let raw = *self.hwnd_raw.lock().unwrap_or_else(|e| e.into_inner());
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(raw as *mut c_void)),
                    WM_NN_REFRESH_UI,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

struct ControlWidgets {
    brand_title: HWND,
    policy_badge: HWND,
    update_action_btn: HWND,
    open_downloads_btn: HWND,
    open_settings_btn: HWND,

    host_header: HWND,
    host_state_lbl: HWND,
    host_toggle_btn: HWND,
    host_copy_btn: HWND,
    host_reissue_btn: HWND,
    host_readonly_check: HWND,
    host_qr_lbl: HWND,
    host_ticket_lbl: HWND,
    host_ticket_edit: HWND,
    host_nat_label: HWND,
    host_active_peer_lbl: HWND,
    host_kick_peer_btn: HWND,

    ctrl_header: HWND,
    ctrl_disconnect_btn: HWND,
    ctrl_ticket_lbl: HWND,
    ctrl_ticket_edit: HWND,
    ctrl_paste_btn: HWND,
    ctrl_connect_btn: HWND,
    ctrl_path_label: HWND,
    ctrl_saved_lbl: HWND,
    ctrl_saved_list: HWND,
    ctrl_reconnect_btn: HWND,
    ctrl_send_file_btn: HWND,
    ctrl_scale_lbl: HWND,
    ctrl_scale_combo: HWND,
    ctrl_win_lbl: HWND,
    ctrl_win_list: HWND,
    ctrl_open_display_btn: HWND,
    ctrl_open_win_btn: HWND,
    ctrl_refresh_win_btn: HWND,
    ctrl_res_combo: HWND,

    status_label: HWND,
}

impl ControlWidgets {
    fn is_canvas_static(&self, h: HWND) -> bool {
        h == self.brand_title || h == self.policy_badge || h == self.status_label
    }

    fn is_muted_static(&self, h: HWND) -> bool {
        h == self.policy_badge
            || h == self.host_state_lbl
            || h == self.host_qr_lbl
            || h == self.host_ticket_lbl
            || h == self.host_nat_label
            || h == self.ctrl_ticket_lbl
            || h == self.ctrl_path_label
            || h == self.ctrl_saved_lbl
            || h == self.ctrl_scale_lbl
            || h == self.ctrl_win_lbl
            || h == self.status_label
    }
}

#[derive(PartialEq, Eq)]
struct ScaleUiSignature {
    visible: bool,
    current_pct: u32,
    recommended_pct: u32,
    supported_pct: Vec<u32>,
    lang: WinLang,
}

#[derive(PartialEq, Eq)]
struct ResUiSignature {
    visible: bool,
    current_w: u32,
    current_h: u32,
    native_w: u32,
    native_h: u32,
    modes: Vec<WinDisplayMode>,
    lang: WinLang,
}

struct ControlWndState {
    widgets: Option<ControlWidgets>,
    snapshot: Arc<Mutex<UiSnapshot>>,
    prefs: Arc<Mutex<SharedPrefs>>,
    cached_qr_ticket: String,
    cached_qr: Option<QrMatrix>,
    cached_scale_sig: ScaleUiSignature,
    cached_res_sig: ResUiSignature,
    on_command: Arc<dyn Fn(UiCommand) + Send + Sync>,
    font_body: HFONT,
    font_title: HFONT,
    font_small: HFONT,
    palette: FluentPalette,
    settings_hwnd: Option<HWND>,
    tray_added: bool,
    force_quit: bool,
}

struct SettingsWidgets {
    sec_net_lbl: HWND,
    policy_lbl: HWND,
    policy_combo: HWND,
    relay_lbl: HWND,
    relay_edit: HWND,
    port_lbl: HWND,
    port_edit: HWND,

    sec_exp_lbl: HWND,
    clipboard_check: HWND,
    audio_check: HWND,
    auto_reconnect_check: HWND,
    lang_lbl: HWND,
    lang_combo: HWND,
    autologin_check: HWND,
    uac_svc_btn: HWND,
    res_mode_lbl: HWND,
    res_mode_combo: HWND,
    view_mode_lbl: HWND,
    view_mode_combo: HWND,
    fps_lbl: HWND,
    fps_combo: HWND,
    bitrate_lbl: HWND,
    bitrate_combo: HWND,
    restore_disp_check: HWND,
    hud_mode_lbl: HWND,
    hud_mode_combo: HWND,
    auto_update_check: HWND,
    check_update_btn: HWND,
    update_status_lbl: HWND,

    sec_sec_lbl: HWND,
    host_id_lbl: HWND,
    host_id_edit: HWND,
    host_auth_lbl: HWND,
    host_auth_list: HWND,
    host_revoke_btn: HWND,
    host_refresh_win_btn: HWND,
}

impl SettingsWidgets {
    fn is_muted_static(&self, h: HWND) -> bool {
        h == self.policy_lbl
            || h == self.relay_lbl
            || h == self.port_lbl
            || h == self.lang_lbl
            || h == self.res_mode_lbl
            || h == self.view_mode_lbl
            || h == self.fps_lbl
            || h == self.bitrate_lbl
            || h == self.hud_mode_lbl
            || h == self.update_status_lbl
            || h == self.host_id_lbl
            || h == self.host_auth_lbl
    }
}

struct SettingsWndState {
    main_hwnd: HWND,
    widgets: Option<SettingsWidgets>,
    snapshot: Arc<Mutex<UiSnapshot>>,
    prefs: Arc<Mutex<SharedPrefs>>,
    on_command: Arc<dyn Fn(UiCommand) + Send + Sync>,
    font_body: HFONT,
    font_title: HFONT,
    palette: FluentPalette,
}

unsafe fn add_tray_icon(hwnd: HWND) -> bool {
    let hinst = GetModuleHandleW(None).unwrap_or_default();
    let icon_res = PCWSTR(std::ptr::without_provenance::<u16>(1));
    let hicon = LoadIconW(Some(hinst.into()), icon_res).unwrap_or_default();
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_NN_TRAY_ICON,
        hIcon: hicon,
        ..Default::default()
    };
    let tip = "NNRemote";
    for (i, ch) in tip.encode_utf16().take(127).enumerate() {
        nid.szTip[i] = ch;
    }
    Shell_NotifyIconW(NIM_ADD, &nid).as_bool()
}

unsafe fn update_tray_tooltip(hwnd: HWND, tip: &str) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_TIP,
        ..Default::default()
    };
    for (i, ch) in tip.encode_utf16().take(127).enumerate() {
        nid.szTip[i] = ch;
    }
    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
}

unsafe fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        ..Default::default()
    };
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
}

unsafe fn show_tray_menu(hwnd: HWND, lang: WinLang) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    let open_txt = to_wide_z(i18n::t(lang, "tray.open"));
    let copy_txt = to_wide_z(i18n::t(lang, "tray.copy_ticket"));
    let quit_txt = to_wide_z(i18n::t(lang, "tray.quit"));
    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_OPEN, PCWSTR(open_txt.as_ptr()));
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        ID_TRAY_COPY_TICKET,
        PCWSTR(copy_txt.as_ptr()),
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_QUIT, PCWSTR(quit_txt.as_ptr()));

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(
        menu,
        TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN,
        pt.x,
        pt.y,
        None,
        hwnd,
        None,
    );
    let _ = DestroyMenu(menu);
}

/// 在当前线程启动原生 Win32 控制中心消息循环（支持 `--minimized` 静默驻留系统托盘）。
pub fn run_control_center<F>(
    initial_snapshot: UiSnapshot,
    start_minimized: bool,
    on_ready: impl FnOnce(ControlUiHandle),
    on_command: F,
) -> Result<(), String>
where
    F: Fn(UiCommand) + Send + Sync + 'static,
{
    let initial_udp_port = initial_snapshot.host_udp_port;
    let initial_res_mode = initial_snapshot.resolution_mode;
    let initial_restore_disp = initial_snapshot.restore_display_on_disconnect;
    let initial_view_mode = initial_snapshot.view_scale_mode;
    let initial_fps = if initial_snapshot.target_fps == 0 {
        60
    } else {
        initial_snapshot.target_fps
    };
    let initial_bitrate = initial_snapshot.max_bitrate_mbps;
    let initial_show_cursor = initial_snapshot.show_remote_cursor;
    let initial_hud_mode = initial_snapshot.stats_overlay_mode;
    let initial_auto_check_updates = initial_snapshot.auto_check_updates;
    let hwnd_raw = Arc::new(Mutex::new(0usize));
    let snapshot = Arc::new(Mutex::new(initial_snapshot));
    let handle = ControlUiHandle {
        hwnd_raw: Arc::clone(&hwnd_raw),
        snapshot: Arc::clone(&snapshot),
    };

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let dark = is_windows_dark_mode();
        let palette = FluentPalette::new(dark);

        let class_name = to_wide_z("NNRemoteControlCenterClass");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(control_wnd_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: palette.canvas_brush,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let settings_cls = to_wide_z("NNRemoteSettingsClass");
        let swc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(settings_wnd_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: palette.canvas_brush,
            lpszClassName: PCWSTR(settings_cls.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&swc);

        let font_body = create_ui_font(-14, 400);
        let font_title = create_ui_font(-16, 600);
        let font_small = create_ui_font(-12, 400);

        let lang_pref = i18n::load_lang_pref();
        let lang = lang_pref.resolve();
        let prefs = Arc::new(Mutex::new(SharedPrefs {
            policy: WinPolicyKind::PublicP2P,
            relay_url: String::new(),
            udp_port: initial_udp_port,
            clipboard_sync: true,
            audio_enabled: true,
            auto_reconnect: true,
            autologin: autostart::is_login_autostart_enabled(),
            resolution_mode: initial_res_mode,
            restore_display_on_disconnect: initial_restore_disp,
            view_scale_mode: initial_view_mode,
            target_fps: initial_fps,
            max_bitrate_mbps: initial_bitrate,
            show_remote_cursor: initial_show_cursor,
            stats_overlay_mode: initial_hud_mode,
            auto_check_updates: initial_auto_check_updates,
            lang_pref,
            lang,
        }));

        let state = Box::new(ControlWndState {
            widgets: None,
            snapshot: Arc::clone(&snapshot),
            prefs,
            cached_qr_ticket: String::new(),
            cached_qr: None,
            cached_scale_sig: ScaleUiSignature {
                visible: false,
                current_pct: 0,
                recommended_pct: 0,
                supported_pct: Vec::new(),
                lang,
            },
            cached_res_sig: ResUiSignature {
                visible: false,
                current_w: 0,
                current_h: 0,
                native_w: 0,
                native_h: 0,
                modes: Vec::new(),
                lang,
            },
            on_command: Arc::new(on_command),
            font_body,
            font_title,
            font_small,
            palette,
            settings_hwnd: None,
            tray_added: false,
            force_quit: false,
        });
        let state_ptr = Box::into_raw(state);

        let title = to_wide_z(i18n::t(lang, "window.title"));
        let style = if start_minimized {
            WS_OVERLAPPEDWINDOW
        } else {
            WS_OVERLAPPEDWINDOW | WS_VISIBLE
        };
        let hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            MAIN_WIN_W,
            MAIN_WIN_H,
            None,
            None,
            Some(hinst.into()),
            Some(state_ptr as *const c_void),
        )
        .map_err(|e| format!("创建控制中心窗口失败: {e}"))?;

        apply_win11_chrome(hwnd, dark);

        *hwnd_raw.lock().unwrap_or_else(|e| e.into_inner()) = hwnd.0 as usize;
        if !start_minimized {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }

        on_ready(handle.clone());
        let _ = PostMessageW(Some(hwnd), WM_NN_REFRESH_UI, WPARAM(0), LPARAM(0));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        *hwnd_raw.lock().unwrap_or_else(|e| e.into_inner()) = 0;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
unsafe fn make_ctrl(
    parent: HWND,
    class: &str,
    text: &str,
    style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: usize,
    font: HFONT,
) -> HWND {
    let cls = to_wide_z(class);
    let txt = to_wide_z(text);
    let hwnd = CreateWindowExW(
        Default::default(),
        PCWSTR(cls.as_ptr()),
        PCWSTR(txt.as_ptr()),
        windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(style),
        x,
        y,
        w,
        h,
        Some(parent),
        Some(HMENU(id as *mut c_void)),
        None,
        None,
    )
    .unwrap_or_default();
    if !font.is_invalid() {
        let _ = SendMessageW(
            hwnd,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
    }
    hwnd
}

unsafe fn get_edit_text(hwnd: HWND) -> String {
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let n = GetWindowTextW(hwnd, &mut buf);
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

unsafe fn set_text(hwnd: HWND, s: &str) {
    let w = to_wide_z(s);
    let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
}

unsafe fn is_checked(hwnd: HWND) -> bool {
    SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 == 1
}

unsafe fn selected_policy(combo: HWND) -> WinPolicyKind {
    match SendMessageW(combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 {
        1 => WinPolicyKind::LanAndTailnet,
        2 => WinPolicyKind::TailnetOnly,
        3 => WinPolicyKind::AllowSelfHostedWan,
        _ => WinPolicyKind::PublicP2P,
    }
}

unsafe fn refill_combo(combo: HWND, items: &[&str], selected_idx: usize) {
    let _ = SendMessageW(combo, CB_RESETCONTENT, Some(WPARAM(0)), Some(LPARAM(0)));
    for item in items {
        let w = to_wide_z(item);
        let _ = SendMessageW(
            combo,
            CB_ADDSTRING,
            Some(WPARAM(0)),
            Some(LPARAM(w.as_ptr() as isize)),
        );
    }
    let _ = SendMessageW(
        combo,
        CB_SETCURSEL,
        Some(WPARAM(selected_idx)),
        Some(LPARAM(0)),
    );
}

unsafe fn build_main_layout(
    hwnd: HWND,
    font_body: HFONT,
    font_title: HFONT,
    font_small: HFONT,
    prefs: &SharedPrefs,
) -> ControlWidgets {
    let lang = prefs.lang;
    let base = WS_CHILD.0 | WS_VISIBLE.0;
    let edit_style = base | WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32;
    let ro_edit = edit_style | ES_READONLY as u32;
    let btn = base | WS_TABSTOP.0 | BS_PUSHBUTTON as u32;
    let chk = base | WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32;
    let lb = base | WS_BORDER.0 | WS_VSCROLL.0 | LBS_NOTIFY as u32;

    // 极简顶部栏：品牌标题 + 当前网络模式摘要 + 右侧「下载目录 / 设置」
    let brand_title = make_ctrl(hwnd, "STATIC", "NNRemote", base, 22, 16, 120, 24, 0, font_title);
    let policy_badge = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, prefs.policy_label_key()),
        base,
        142,
        19,
        420,
        20,
        0,
        font_small,
    );
    let update_action_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "update.check"),
        btn,
        574,
        13,
        108,
        30,
        ID_UPDATE_ACTION_BTN,
        font_body,
    );
    let open_downloads_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "ctrl.open_downloads"),
        btn,
        690,
        13,
        94,
        30,
        ID_OPEN_DOWNLOADS_BTN,
        font_body,
    );
    let open_settings_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "top.settings"),
        btn,
        794,
        13,
        90,
        30,
        ID_OPEN_SETTINGS_BTN,
        font_body,
    );

    // 左卡：允许连接本机 (x: 20..444, y: 58..548)
    let host_header = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "host.header"),
        base,
        38,
        74,
        240,
        24,
        0,
        font_title,
    );
    let host_state_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "host.state_off"),
        base,
        310,
        78,
        116,
        20,
        0,
        font_small,
    );
    let host_toggle_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "host.start"),
        btn,
        38,
        114,
        122,
        30,
        ID_HOST_TOGGLE_BTN,
        font_body,
    );
    let host_copy_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "host.copy"),
        btn,
        168,
        114,
        96,
        30,
        ID_HOST_COPY_TICKET_BTN,
        font_body,
    );
    let host_reissue_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "host.reissue"),
        btn,
        272,
        114,
        78,
        30,
        ID_HOST_REISSUE_BTN,
        font_body,
    );
    let host_readonly_check = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "host.readonly"),
        chk,
        358,
        118,
        76,
        22,
        ID_HOST_READONLY_CHECK,
        font_small,
    );

    // 居中二维码区 (y: 166..366) + 扫码提示
    let host_qr_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "host.qr_lbl"),
        base,
        96,
        374,
        272,
        20,
        0,
        font_small,
    );

    let host_ticket_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "host.ticket_lbl"),
        base,
        38,
        406,
        260,
        20,
        0,
        font_small,
    );
    let host_ticket_edit = make_ctrl(
        hwnd,
        "EDIT",
        "",
        ro_edit,
        38,
        428,
        388,
        26,
        ID_HOST_TICKET_EDIT,
        font_body,
    );
    let host_nat_label = make_ctrl(hwnd, "STATIC", "", base, 38, 462, 388, 34, 0, font_small);
    let host_active_peer_lbl = make_ctrl(hwnd, "STATIC", "", WS_CHILD.0, 38, 506, 304, 22, 0, font_small);
    let host_kick_peer_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "host.disconnect_peer"),
        WS_CHILD.0 | WS_TABSTOP.0 | BS_PUSHBUTTON as u32,
        348,
        502,
        78,
        28,
        ID_HOST_KICK_PEER_BTN,
        font_small,
    );

    // 右卡：连接到其他电脑 (x: 460..884, y: 58..548)
    let ctrl_header = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "ctrl.header"),
        base,
        478,
        74,
        270,
        24,
        0,
        font_title,
    );
    let ctrl_disconnect_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "ctrl.disconnect"),
        btn,
        788,
        72,
        78,
        28,
        ID_CTRL_DISCONNECT_BTN,
        font_body,
    );

    let ctrl_ticket_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "ctrl.ticket_lbl"),
        base,
        478,
        112,
        280,
        20,
        0,
        font_small,
    );
    let ctrl_ticket_edit = make_ctrl(
        hwnd,
        "EDIT",
        "",
        edit_style,
        478,
        134,
        244,
        28,
        ID_CTRL_TICKET_EDIT,
        font_body,
    );
    let ctrl_paste_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "ctrl.paste"),
        btn,
        730,
        133,
        58,
        30,
        ID_CTRL_PASTE_BTN,
        font_body,
    );
    let ctrl_connect_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "ctrl.connect"),
        btn,
        794,
        133,
        72,
        30,
        ID_CTRL_CONNECT_BTN,
        font_body,
    );

    let ctrl_path_label = make_ctrl(
        hwnd,
        "STATIC",
        &format!(
            "{} {}",
            i18n::t(lang, "ctrl.path_prefix"),
            i18n::t(lang, "ctrl.disconnected")
        ),
        base,
        478,
        172,
        388,
        20,
        ID_CTRL_PATH_LABEL,
        font_small,
    );

    let ctrl_saved_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "ctrl.saved_lbl"),
        base,
        478,
        200,
        340,
        20,
        0,
        font_small,
    );
    let ctrl_saved_list = make_ctrl(
        hwnd,
        "LISTBOX",
        "",
        lb,
        478,
        222,
        388,
        88,
        ID_CTRL_SAVED_LIST,
        font_body,
    );
    let ctrl_reconnect_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "ctrl.reconnect"),
        btn,
        478,
        318,
        124,
        28,
        ID_CTRL_RECONNECT_BTN,
        font_body,
    );
    let ctrl_send_file_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "ctrl.send_file"),
        btn,
        610,
        318,
        92,
        28,
        ID_CTRL_SEND_FILE_BTN,
        font_body,
    );
    let ctrl_scale_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "ctrl.scale_lbl"),
        WS_CHILD.0,
        708,
        323,
        52,
        20,
        0,
        font_small,
    );
    let ctrl_scale_combo = make_ctrl(
        hwnd,
        "COMBOBOX",
        "",
        WS_CHILD.0 | WS_TABSTOP.0 | CBS_DROPDOWNLIST as u32,
        762,
        319,
        104,
        180,
        ID_CTRL_SCALE_COMBO,
        font_small,
    );

    let ctrl_win_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "ctrl.win_lbl"),
        base,
        478,
        358,
        340,
        20,
        0,
        font_small,
    );
    let ctrl_win_list = make_ctrl(
        hwnd,
        "LISTBOX",
        "",
        lb,
        478,
        380,
        388,
        116,
        ID_CTRL_WIN_LIST,
        font_body,
    );
    let ctrl_open_display_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "ctrl.open_display"),
        btn,
        478,
        504,
        96,
        28,
        ID_CTRL_OPEN_DISPLAY_BTN,
        font_body,
    );
    let ctrl_open_win_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "ctrl.open_win"),
        btn,
        580,
        504,
        96,
        28,
        ID_CTRL_OPEN_WIN_BTN,
        font_body,
    );
    let ctrl_refresh_win_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "ctrl.refresh_win"),
        btn,
        682,
        504,
        62,
        28,
        ID_CTRL_REFRESH_WIN_BTN,
        font_body,
    );
    let ctrl_res_combo = make_ctrl(
        hwnd,
        "COMBOBOX",
        "",
        WS_CHILD.0 | WS_TABSTOP.0 | CBS_DROPDOWNLIST as u32,
        750,
        505,
        116,
        200,
        ID_CTRL_RES_COMBO,
        font_small,
    );

    // 底部安静状态行
    let status_label = make_ctrl(
        hwnd,
        "STATIC",
        &format!(
            "{} {}",
            i18n::t(lang, "status.prefix"),
            i18n::t(lang, "status.ready")
        ),
        base,
        22,
        558,
        860,
        20,
        ID_STATUS_LABEL,
        font_small,
    );

    ControlWidgets {
        brand_title,
        policy_badge,
        update_action_btn,
        open_downloads_btn,
        open_settings_btn,
        host_header,
        host_state_lbl,
        host_toggle_btn,
        host_copy_btn,
        host_reissue_btn,
        host_readonly_check,
        host_qr_lbl,
        host_ticket_lbl,
        host_ticket_edit,
        host_nat_label,
        host_active_peer_lbl,
        host_kick_peer_btn,
        ctrl_header,
        ctrl_disconnect_btn,
        ctrl_ticket_lbl,
        ctrl_ticket_edit,
        ctrl_paste_btn,
        ctrl_connect_btn,
        ctrl_path_label,
        ctrl_saved_lbl,
        ctrl_saved_list,
        ctrl_reconnect_btn,
        ctrl_send_file_btn,
        ctrl_scale_lbl,
        ctrl_scale_combo,
        ctrl_win_lbl,
        ctrl_win_list,
        ctrl_open_display_btn,
        ctrl_open_win_btn,
        ctrl_refresh_win_btn,
        ctrl_res_combo,
        status_label,
    }
}

unsafe fn build_settings_layout(
    hwnd: HWND,
    font_body: HFONT,
    font_title: HFONT,
    prefs: &SharedPrefs,
) -> SettingsWidgets {
    let lang = prefs.lang;
    let base = WS_CHILD.0 | WS_VISIBLE.0;
    let edit_style = base | WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32;
    let ro_edit = edit_style | ES_READONLY as u32;
    let btn = base | WS_TABSTOP.0 | BS_PUSHBUTTON as u32;
    let chk = base | WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32;
    let lb = base | WS_BORDER.0 | WS_VSCROLL.0 | LBS_NOTIFY as u32;

    // 分组 1：网络与打洞 (y: 16..150)
    let sec_net_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "settings.sec.network"),
        base,
        34,
        28,
        320,
        22,
        0,
        font_title,
    );
    let policy_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "top.policy"),
        base,
        34,
        60,
        100,
        22,
        0,
        font_body,
    );
    let policy_combo = make_ctrl(
        hwnd,
        "COMBOBOX",
        "",
        base | WS_TABSTOP.0 | CBS_DROPDOWNLIST as u32,
        142,
        56,
        360,
        160,
        ID_SET_POLICY_COMBO,
        font_body,
    );
    refill_combo(
        policy_combo,
        &[
            i18n::t(lang, "policy.public_p2p"),
            i18n::t(lang, "policy.lan_tailnet"),
            i18n::t(lang, "policy.tailnet"),
            i18n::t(lang, "policy.wan"),
        ],
        prefs.policy_index(),
    );
    let relay_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "top.relay"),
        base,
        34,
        92,
        100,
        22,
        0,
        font_body,
    );
    let relay_edit = make_ctrl(
        hwnd,
        "EDIT",
        &prefs.relay_url,
        edit_style,
        142,
        88,
        204,
        24,
        ID_SET_RELAY_EDIT,
        font_body,
    );
    let port_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "host.udp_port"),
        base,
        356,
        92,
        84,
        22,
        0,
        font_body,
    );
    let port_str = prefs.udp_port.to_string();
    let port_edit = make_ctrl(
        hwnd,
        "EDIT",
        &port_str,
        edit_style,
        442,
        88,
        60,
        24,
        ID_SET_PORT_EDIT,
        font_body,
    );

    // 分组 2：体验与系统 (y: 164..294)
    let sec_exp_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "settings.sec.experience"),
        base,
        34,
        176,
        320,
        22,
        0,
        font_title,
    );
    let clipboard_check = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "top.clipboard"),
        chk,
        34,
        206,
        148,
        22,
        ID_SET_CLIPBOARD_CHECK,
        font_body,
    );
    let _ = SendMessageW(
        clipboard_check,
        BM_SETCHECK,
        Some(WPARAM(usize::from(prefs.clipboard_sync))),
        Some(LPARAM(0)),
    );
    let audio_check = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "top.audio"),
        chk,
        190,
        206,
        140,
        22,
        ID_SET_AUDIO_CHECK,
        font_body,
    );
    let _ = SendMessageW(
        audio_check,
        BM_SETCHECK,
        Some(WPARAM(usize::from(prefs.audio_enabled))),
        Some(LPARAM(0)),
    );
    let auto_reconnect_check = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "ctrl.auto_reconnect"),
        chk,
        340,
        206,
        162,
        22,
        ID_SET_AUTO_RECONNECT_CHECK,
        font_body,
    );
    let _ = SendMessageW(
        auto_reconnect_check,
        BM_SETCHECK,
        Some(WPARAM(usize::from(prefs.auto_reconnect))),
        Some(LPARAM(0)),
    );

    let lang_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "top.lang"),
        base,
        34,
        248,
        88,
        22,
        0,
        font_body,
    );
    let lang_combo = make_ctrl(
        hwnd,
        "COMBOBOX",
        "",
        base | WS_TABSTOP.0 | CBS_DROPDOWNLIST as u32,
        124,
        244,
        142,
        160,
        ID_SET_LANG_COMBO,
        font_body,
    );
    refill_combo(
        lang_combo,
        &[
            i18n::t(lang, "lang.auto"),
            "English",
            "简体中文",
            "Русский",
            "Français",
        ],
        prefs.lang_pref.to_index(),
    );
    let autologin_check = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "top.autologin"),
        chk,
        278,
        248,
        112,
        22,
        ID_SET_AUTOLOGIN_CHECK,
        font_body,
    );
    let _ = SendMessageW(
        autologin_check,
        BM_SETCHECK,
        Some(WPARAM(usize::from(prefs.autologin))),
        Some(LPARAM(0)),
    );
    let uac_svc_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "top.uac_svc"),
        btn,
        396,
        244,
        108,
        28,
        ID_SET_UAC_SERVICE_BTN,
        font_body,
    );

    // Parsec / UU 远程风格显示与画质偏好行
    let res_mode_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "set.res_lbl"),
        base,
        34,
        288,
        88,
        22,
        0,
        font_body,
    );
    let res_mode_combo = make_ctrl(
        hwnd,
        "COMBOBOX",
        "",
        base | WS_TABSTOP.0 | CBS_DROPDOWNLIST as u32,
        124,
        284,
        142,
        180,
        ID_SET_RES_MODE_COMBO,
        font_body,
    );
    refill_combo(
        res_mode_combo,
        &[
            i18n::t(lang, "set.res.keep"),
            i18n::t(lang, "set.res.match"),
            "1920x1080",
            "2560x1440",
            "3840x2160",
        ],
        prefs.res_mode_index(),
    );
    let view_mode_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "set.view_lbl"),
        base,
        278,
        288,
        52,
        22,
        0,
        font_body,
    );
    let view_mode_combo = make_ctrl(
        hwnd,
        "COMBOBOX",
        "",
        base | WS_TABSTOP.0 | CBS_DROPDOWNLIST as u32,
        334,
        284,
        170,
        140,
        ID_SET_VIEW_MODE_COMBO,
        font_body,
    );
    refill_combo(
        view_mode_combo,
        &[
            i18n::t(lang, "set.view.fit"),
            i18n::t(lang, "set.view.fill"),
            i18n::t(lang, "set.view.orig"),
        ],
        prefs.view_mode_index(),
    );

    let fps_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "set.fps_lbl"),
        base,
        34,
        326,
        88,
        22,
        0,
        font_body,
    );
    let fps_combo = make_ctrl(
        hwnd,
        "COMBOBOX",
        "",
        base | WS_TABSTOP.0 | CBS_DROPDOWNLIST as u32,
        124,
        322,
        142,
        140,
        ID_SET_FPS_COMBO,
        font_body,
    );
    refill_combo(fps_combo, &["30 FPS", "60 FPS", "120 FPS"], prefs.fps_index());

    let bitrate_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "set.br_lbl"),
        base,
        278,
        326,
        52,
        22,
        0,
        font_body,
    );
    let bitrate_combo = make_ctrl(
        hwnd,
        "COMBOBOX",
        "",
        base | WS_TABSTOP.0 | CBS_DROPDOWNLIST as u32,
        334,
        322,
        170,
        160,
        ID_SET_BITRATE_COMBO,
        font_body,
    );
    refill_combo(
        bitrate_combo,
        &[
            i18n::t(lang, "set.br.auto"),
            "10 Mbps",
            "20 Mbps",
            "35 Mbps",
            "50 Mbps",
        ],
        prefs.bitrate_index(),
    );

    let restore_disp_check = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "set.restore_disp"),
        chk,
        34,
        360,
        460,
        22,
        ID_SET_RESTORE_DISP_CHECK,
        font_body,
    );
    let _ = SendMessageW(
        restore_disp_check,
        BM_SETCHECK,
        Some(WPARAM(usize::from(prefs.restore_display_on_disconnect))),
        Some(LPARAM(0)),
    );

    let hud_mode_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "hud.label"),
        base,
        34,
        392,
        88,
        22,
        0,
        font_body,
    );
    let hud_mode_combo = make_ctrl(
        hwnd,
        "COMBOBOX",
        "",
        base | WS_TABSTOP.0 | CBS_DROPDOWNLIST as u32,
        124,
        388,
        142,
        140,
        ID_SET_HUD_MODE_COMBO,
        font_body,
    );
    refill_combo(
        hud_mode_combo,
        &[
            i18n::t(lang, "hud.off"),
            i18n::t(lang, "hud.compact"),
            i18n::t(lang, "hud.detailed"),
        ],
        prefs.hud_mode_index(),
    );
    let auto_update_check = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "update.auto"),
        chk,
        278,
        392,
        226,
        22,
        ID_SET_AUTO_UPDATE_CHECK,
        font_body,
    );
    let _ = SendMessageW(
        auto_update_check,
        BM_SETCHECK,
        Some(WPARAM(usize::from(prefs.auto_check_updates))),
        Some(LPARAM(0)),
    );
    let check_update_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "update.check"),
        btn,
        34,
        422,
        136,
        26,
        ID_SET_CHECK_UPDATE_BTN,
        font_body,
    );
    let update_status_lbl = make_ctrl(
        hwnd,
        "STATIC",
        "",
        base,
        180,
        426,
        324,
        20,
        0,
        font_body,
    );

    // 分组 3：安全与可访问设备 (y: 470..658)
    let sec_sec_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "settings.sec.security"),
        base,
        34,
        482,
        320,
        22,
        0,
        font_title,
    );
    let host_id_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "host.id_lbl"),
        base,
        34,
        510,
        200,
        20,
        0,
        font_body,
    );
    let host_id_edit = make_ctrl(
        hwnd,
        "EDIT",
        "",
        ro_edit,
        236,
        508,
        268,
        24,
        ID_SET_HOST_ID_EDIT,
        font_body,
    );
    let host_auth_lbl = make_ctrl(
        hwnd,
        "STATIC",
        i18n::t(lang, "host.auth_lbl"),
        base,
        34,
        540,
        240,
        20,
        0,
        font_body,
    );
    let host_auth_list = make_ctrl(
        hwnd,
        "LISTBOX",
        "",
        lb,
        34,
        562,
        332,
        82,
        ID_SET_HOST_AUTH_LIST,
        font_body,
    );
    let host_revoke_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "host.revoke"),
        btn,
        376,
        562,
        128,
        28,
        ID_SET_HOST_REVOKE_BTN,
        font_body,
    );
    let host_refresh_win_btn = make_ctrl(
        hwnd,
        "BUTTON",
        i18n::t(lang, "host.refresh_win"),
        btn,
        376,
        598,
        128,
        28,
        ID_SET_HOST_REFRESH_WIN_BTN,
        font_body,
    );

    SettingsWidgets {
        sec_net_lbl,
        policy_lbl,
        policy_combo,
        relay_lbl,
        relay_edit,
        port_lbl,
        port_edit,
        sec_exp_lbl,
        clipboard_check,
        audio_check,
        auto_reconnect_check,
        lang_lbl,
        lang_combo,
        autologin_check,
        uac_svc_btn,
        res_mode_lbl,
        res_mode_combo,
        view_mode_lbl,
        view_mode_combo,
        fps_lbl,
        fps_combo,
        bitrate_lbl,
        bitrate_combo,
        restore_disp_check,
        hud_mode_lbl,
        hud_mode_combo,
        auto_update_check,
        check_update_btn,
        update_status_lbl,
        sec_sec_lbl,
        host_id_lbl,
        host_id_edit,
        host_auth_lbl,
        host_auth_list,
        host_revoke_btn,
        host_refresh_win_btn,
    }
}

unsafe fn apply_language_to_main(hwnd: HWND, w: &ControlWidgets, prefs: &SharedPrefs) {
    let lang = prefs.lang;
    set_text(hwnd, i18n::t(lang, "window.title"));
    set_text(w.policy_badge, i18n::t(lang, prefs.policy_label_key()));
    set_text(w.open_downloads_btn, i18n::t(lang, "ctrl.open_downloads"));
    set_text(w.open_settings_btn, i18n::t(lang, "top.settings"));
    set_text(w.host_header, i18n::t(lang, "host.header"));
    set_text(w.host_readonly_check, i18n::t(lang, "host.readonly"));
    set_text(w.host_reissue_btn, i18n::t(lang, "host.reissue"));
    set_text(w.host_copy_btn, i18n::t(lang, "host.copy"));
    set_text(w.host_qr_lbl, i18n::t(lang, "host.qr_lbl"));
    set_text(w.host_ticket_lbl, i18n::t(lang, "host.ticket_lbl"));
    set_text(w.host_kick_peer_btn, i18n::t(lang, "host.disconnect_peer"));
    set_text(w.ctrl_header, i18n::t(lang, "ctrl.header"));
    set_text(w.ctrl_disconnect_btn, i18n::t(lang, "ctrl.disconnect"));
    set_text(w.ctrl_ticket_lbl, i18n::t(lang, "ctrl.ticket_lbl"));
    set_text(w.ctrl_paste_btn, i18n::t(lang, "ctrl.paste"));
    set_text(w.ctrl_connect_btn, i18n::t(lang, "ctrl.connect"));
    set_text(w.ctrl_saved_lbl, i18n::t(lang, "ctrl.saved_lbl"));
    set_text(w.ctrl_reconnect_btn, i18n::t(lang, "ctrl.reconnect"));
    set_text(w.ctrl_send_file_btn, i18n::t(lang, "ctrl.send_file"));
    set_text(w.ctrl_scale_lbl, i18n::t(lang, "ctrl.scale_lbl"));
    set_text(w.ctrl_win_lbl, i18n::t(lang, "ctrl.win_lbl"));
    set_text(w.ctrl_open_display_btn, i18n::t(lang, "ctrl.open_display"));
    set_text(w.ctrl_open_win_btn, i18n::t(lang, "ctrl.open_win"));
    set_text(w.ctrl_refresh_win_btn, i18n::t(lang, "ctrl.refresh_win"));
}

unsafe fn apply_language_to_settings(hwnd: HWND, w: &SettingsWidgets, prefs: &SharedPrefs) {
    let lang = prefs.lang;
    set_text(hwnd, i18n::t(lang, "settings.title"));
    set_text(w.sec_net_lbl, i18n::t(lang, "settings.sec.network"));
    set_text(w.policy_lbl, i18n::t(lang, "top.policy"));
    refill_combo(
        w.policy_combo,
        &[
            i18n::t(lang, "policy.public_p2p"),
            i18n::t(lang, "policy.lan_tailnet"),
            i18n::t(lang, "policy.tailnet"),
            i18n::t(lang, "policy.wan"),
        ],
        prefs.policy_index(),
    );
    set_text(w.relay_lbl, i18n::t(lang, "top.relay"));
    set_text(w.port_lbl, i18n::t(lang, "host.udp_port"));
    set_text(w.sec_exp_lbl, i18n::t(lang, "settings.sec.experience"));
    set_text(w.clipboard_check, i18n::t(lang, "top.clipboard"));
    set_text(w.audio_check, i18n::t(lang, "top.audio"));
    set_text(w.auto_reconnect_check, i18n::t(lang, "ctrl.auto_reconnect"));
    set_text(w.lang_lbl, i18n::t(lang, "top.lang"));
    refill_combo(
        w.lang_combo,
        &[
            i18n::t(lang, "lang.auto"),
            "English",
            "简体中文",
            "Русский",
            "Français",
        ],
        prefs.lang_pref.to_index(),
    );
    set_text(w.autologin_check, i18n::t(lang, "top.autologin"));
    set_text(w.uac_svc_btn, i18n::t(lang, "top.uac_svc"));
    set_text(w.res_mode_lbl, i18n::t(lang, "set.res_lbl"));
    refill_combo(
        w.res_mode_combo,
        &[
            i18n::t(lang, "set.res.keep"),
            i18n::t(lang, "set.res.match"),
            "1920x1080",
            "2560x1440",
            "3840x2160",
        ],
        prefs.res_mode_index(),
    );
    set_text(w.view_mode_lbl, i18n::t(lang, "set.view_lbl"));
    refill_combo(
        w.view_mode_combo,
        &[
            i18n::t(lang, "set.view.fit"),
            i18n::t(lang, "set.view.fill"),
            i18n::t(lang, "set.view.orig"),
        ],
        prefs.view_mode_index(),
    );
    set_text(w.fps_lbl, i18n::t(lang, "set.fps_lbl"));
    set_text(w.bitrate_lbl, i18n::t(lang, "set.br_lbl"));
    refill_combo(
        w.bitrate_combo,
        &[
            i18n::t(lang, "set.br.auto"),
            "10 Mbps",
            "20 Mbps",
            "35 Mbps",
            "50 Mbps",
        ],
        prefs.bitrate_index(),
    );
    set_text(w.restore_disp_check, i18n::t(lang, "set.restore_disp"));
    set_text(w.hud_mode_lbl, i18n::t(lang, "hud.label"));
    refill_combo(
        w.hud_mode_combo,
        &[
            i18n::t(lang, "hud.off"),
            i18n::t(lang, "hud.compact"),
            i18n::t(lang, "hud.detailed"),
        ],
        prefs.hud_mode_index(),
    );
    set_text(w.auto_update_check, i18n::t(lang, "update.auto"));
    set_text(w.check_update_btn, i18n::t(lang, "update.check"));
    set_text(w.sec_sec_lbl, i18n::t(lang, "settings.sec.security"));
    set_text(w.host_id_lbl, i18n::t(lang, "host.id_lbl"));
    set_text(w.host_auth_lbl, i18n::t(lang, "host.auth_lbl"));
    set_text(w.host_revoke_btn, i18n::t(lang, "host.revoke"));
    set_text(w.host_refresh_win_btn, i18n::t(lang, "host.refresh_win"));
}

fn format_bps_compact(bps: u64) -> String {
    if bps >= 1_000_000 {
        format!("{:.1} Mbps", (bps as f64) / 1_000_000.0)
    } else if bps >= 1_000 {
        format!("{:.0} Kbps", (bps as f64) / 1_000.0)
    } else {
        format!("{bps} bps")
    }
}

unsafe fn apply_snapshot_to_main(
    hwnd: HWND,
    tray_added: bool,
    w: &ControlWidgets,
    snap: &UiSnapshot,
    prefs: &SharedPrefs,
    cached_scale_sig: &mut ScaleUiSignature,
    cached_res_sig: &mut ResUiSignature,
) {
    let lang = prefs.lang;
    set_text(w.policy_badge, i18n::t(lang, prefs.policy_label_key()));

    // 顶部更新按钮：发现新版本时变为「安装 vX.Y.Z」，下载中显示百分比，否则显示「检查更新」
    let upd_btn_label = if snap.update_status.downloading {
        format!("{}%", snap.update_status.download_progress_pct)
    } else if snap.update_status.verifying {
        "SHA-256…".to_string()
    } else if snap.update_status.update_available {
        format!("{} v{}", i18n::t(lang, "update.install"), snap.update_status.latest_version)
    } else {
        i18n::t(lang, "update.check").to_string()
    };
    set_text(w.update_action_btn, &upd_btn_label);
    let _ = EnableWindow(
        w.update_action_btn,
        !snap.update_status.checking && !snap.update_status.downloading && !snap.update_status.verifying,
    );
    set_text(
        w.host_state_lbl,
        if snap.host_running {
            i18n::t(lang, "host.state_on")
        } else {
            i18n::t(lang, "host.state_off")
        },
    );
    set_text(
        w.host_toggle_btn,
        if snap.host_running {
            i18n::t(lang, "host.stop")
        } else {
            i18n::t(lang, "host.start")
        },
    );
    let _ = EnableWindow(w.host_copy_btn, snap.host_running && !snap.current_ticket.is_empty());
    let _ = EnableWindow(w.host_reissue_btn, snap.host_running);
    set_text(w.host_ticket_edit, &snap.current_ticket);

    if snap.host_running && !snap.host_nat_diag_code.is_empty() {
        let key = format!("nat.{}", snap.host_nat_diag_code);
        let hint = i18n::t(lang, &key);
        let upnp = if snap.host_portmapper_enabled {
            "UPnP"
        } else {
            "Local"
        };
        set_text(
            w.host_nat_label,
            &format!("{hint}  (UDP :{} · {upnp})", snap.host_udp_port),
        );
    } else {
        set_text(w.host_nat_label, "");
    }

    // 被控端实时连入状态 + 一键踢出断开 + 系统托盘悬停提示同步
    if snap.host_running && !snap.active_host_sessions.is_empty() {
        let first = &snap.active_host_sessions[0];
        let peer_name = if first.client_label.is_empty() {
            &first.peer_id[..first.peer_id.len().min(10)]
        } else {
            &first.client_label
        };
        let role_tag = if first.read_only {
            i18n::t(lang, "host.viewed_by")
        } else {
            i18n::t(lang, "host.controlled_by")
        };
        let mode_tag = if first.is_relay { "Relay" } else { "P2P" };
        let extra = if snap.active_host_sessions.len() > 1 {
            format!(" (+{})", snap.active_host_sessions.len() - 1)
        } else {
            String::new()
        };
        let active_text = format!(
            "{role_tag}: {peer_name}{extra} · {mode_tag} {:.1}ms · ↑{}",
            first.rtt_ms,
            format_bps_compact(first.tx_bps)
        );
        set_text(w.host_active_peer_lbl, &active_text);
        let _ = ShowWindow(w.host_active_peer_lbl, SW_SHOW);
        let _ = ShowWindow(w.host_kick_peer_btn, SW_SHOW);
        if tray_added {
            update_tray_tooltip(hwnd, &format!("NNRemote — {active_text}"));
        }
    } else {
        let _ = ShowWindow(w.host_active_peer_lbl, SW_HIDE);
        let _ = ShowWindow(w.host_kick_peer_btn, SW_HIDE);
        if tray_added {
            let tip = if snap.host_running {
                format!("NNRemote — {}", i18n::t(lang, "host.state_on"))
            } else {
                "NNRemote".to_string()
            };
            update_tray_tooltip(hwnd, &tip);
        }
    }

    let _ = EnableWindow(w.ctrl_disconnect_btn, snap.controller_connected || snap.reconnecting);
    let _ = EnableWindow(w.ctrl_send_file_btn, snap.controller_connected);
    let _ = EnableWindow(w.ctrl_open_display_btn, snap.controller_connected);
    let _ = EnableWindow(w.ctrl_open_win_btn, snap.controller_connected);
    let _ = EnableWindow(w.ctrl_refresh_win_btn, snap.controller_connected);

    let scale_visible = snap.controller_connected
        && snap.remote_display_scale.supported
        && !snap.remote_display_scale.supported_scales_pct.is_empty();
    let _ = ShowWindow(w.ctrl_scale_lbl, if scale_visible { SW_SHOW } else { SW_HIDE });
    let _ = ShowWindow(
        w.ctrl_scale_combo,
        if scale_visible { SW_SHOW } else { SW_HIDE },
    );
    let _ = EnableWindow(w.ctrl_scale_combo, scale_visible);
    let next_scale_sig = ScaleUiSignature {
        visible: scale_visible,
        current_pct: snap.remote_display_scale.current_scale_pct,
        recommended_pct: snap.remote_display_scale.recommended_scale_pct,
        supported_pct: snap.remote_display_scale.supported_scales_pct.clone(),
        lang,
    };
    if next_scale_sig != *cached_scale_sig {
        *cached_scale_sig = next_scale_sig;
        if scale_visible {
            let rec_tag = i18n::t(lang, "ctrl.scale_rec");
            let labels: Vec<String> = snap
                .remote_display_scale
                .supported_scales_pct
                .iter()
                .map(|&pct| {
                    if pct == snap.remote_display_scale.recommended_scale_pct {
                        format!("{pct}% ({rec_tag})")
                    } else {
                        format!("{pct}%")
                    }
                })
                .collect();
            let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            let sel_idx = snap
                .remote_display_scale
                .supported_scales_pct
                .iter()
                .position(|&p| p == snap.remote_display_scale.current_scale_pct)
                .unwrap_or(0);
            refill_combo(w.ctrl_scale_combo, &refs, sel_idx);
        } else {
            let _ = SendMessageW(
                w.ctrl_scale_combo,
                CB_RESETCONTENT,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
        }
    }

    let res_visible = snap.controller_connected
        && snap.remote_display_modes.supported
        && !snap.remote_display_modes.modes.is_empty();
    let _ = ShowWindow(w.ctrl_res_combo, if res_visible { SW_SHOW } else { SW_HIDE });
    let _ = EnableWindow(w.ctrl_res_combo, res_visible);
    let next_res_sig = ResUiSignature {
        visible: res_visible,
        current_w: snap.remote_display_modes.current_width,
        current_h: snap.remote_display_modes.current_height,
        native_w: snap.remote_display_modes.native_width,
        native_h: snap.remote_display_modes.native_height,
        modes: snap.remote_display_modes.modes.iter().take(12).copied().collect(),
        lang,
    };
    if next_res_sig != *cached_res_sig {
        *cached_res_sig = next_res_sig;
        if res_visible {
            let mut items: Vec<String> = vec![
                format!(
                    "{}x{}",
                    snap.remote_display_modes.current_width,
                    snap.remote_display_modes.current_height
                ),
                i18n::t(lang, "ctrl.res_match").to_string(),
                i18n::t(lang, "ctrl.res_restore").to_string(),
            ];
            for m in snap.remote_display_modes.modes.iter().take(12) {
                items.push(format!("{}x{}", m.width, m.height));
            }
            let refs: Vec<&str> = items.iter().map(String::as_str).collect();
            refill_combo(w.ctrl_res_combo, &refs, 0);
        } else {
            let _ = SendMessageW(
                w.ctrl_res_combo,
                CB_RESETCONTENT,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
        }
    }

    let _ = SendMessageW(
        w.ctrl_saved_list,
        LB_RESETCONTENT,
        Some(WPARAM(0)),
        Some(LPARAM(0)),
    );
    for h in &snap.known_hosts {
        let line = format!(
            "{} ({})",
            h.label,
            &h.host_id[..h.host_id.len().min(12)]
        );
        let wide = to_wide_z(&line);
        let _ = SendMessageW(
            w.ctrl_saved_list,
            LB_ADDSTRING,
            Some(WPARAM(0)),
            Some(LPARAM(wide.as_ptr() as isize)),
        );
    }

    let _ = SendMessageW(
        w.ctrl_win_list,
        LB_RESETCONTENT,
        Some(WPARAM(0)),
        Some(LPARAM(0)),
    );
    for rw in &snap.remote_windows {
        let tag = if rw.protected_content {
            " [DRM]"
        } else if rw.minimized {
            " [Min]"
        } else {
            ""
        };
        let line = format!("{} ({}x{}){}", rw.title, rw.width, rw.height, tag);
        let wide = to_wide_z(&line);
        let _ = SendMessageW(
            w.ctrl_win_list,
            LB_ADDSTRING,
            Some(WPARAM(0)),
            Some(LPARAM(wide.as_ptr() as isize)),
        );
    }

    let path_str = if snap.controller_connected {
        let mut base = if snap.path_badge.is_empty() {
            format!(
                "{} {}",
                i18n::t(lang, "ctrl.path_prefix"),
                i18n::t(lang, "ctrl.connected")
            )
        } else {
            format!("{} {}", i18n::t(lang, "ctrl.path_prefix"), snap.path_badge)
        };
        if snap.controller_stats.rx_bps > 0 || snap.controller_stats.fps > 0.0 {
            base.push_str(&format!(
                " · ↓{} · {:.0}fps",
                format_bps_compact(snap.controller_stats.rx_bps),
                snap.controller_stats.fps
            ));
        }
        if !snap.ctrl_nat_diag_code.is_empty() && snap.ctrl_nat_diag_code != "DIRECT_P2P" {
            let key = format!("nat.{}", snap.ctrl_nat_diag_code);
            let hint = i18n::t(lang, &key);
            if !hint.is_empty() {
                format!("{base} · {hint}")
            } else {
                base
            }
        } else {
            base
        }
    } else {
        format!(
            "{} {}",
            i18n::t(lang, "ctrl.path_prefix"),
            i18n::t(lang, "ctrl.disconnected")
        )
    };
    set_text(w.ctrl_path_label, &path_str);
    set_text(
        w.status_label,
        &format!("{} {}", i18n::t(lang, "status.prefix"), snap.status_text),
    );
}

unsafe fn apply_snapshot_to_settings(w: &SettingsWidgets, snap: &UiSnapshot, lang: WinLang) {
    set_text(w.host_id_edit, &snap.host_endpoint_id);
    let _ = EnableWindow(w.port_edit, !snap.host_running);
    let upd_label = if snap.update_status.update_available {
        format!("{} v{}", i18n::t(lang, "update.install"), snap.update_status.latest_version)
    } else {
        i18n::t(lang, "update.check").to_string()
    };
    set_text(w.check_update_btn, &upd_label);
    let _ = EnableWindow(
        w.check_update_btn,
        !snap.update_status.checking && !snap.update_status.downloading && !snap.update_status.verifying,
    );
    set_text(w.update_status_lbl, &snap.update_status.status_message);
    let _ = SendMessageW(
        w.host_auth_list,
        LB_RESETCONTENT,
        Some(WPARAM(0)),
        Some(LPARAM(0)),
    );
    for c in &snap.authorized_controllers {
        let state_str = if c.revoked {
            i18n::t(lang, "host.revoked_tag")
        } else {
            i18n::t(lang, "host.active_tag")
        };
        let line = format!(
            "{} {} ({})",
            state_str,
            c.label,
            &c.controller_id[..c.controller_id.len().min(12)]
        );
        let wide = to_wide_z(&line);
        let _ = SendMessageW(
            w.host_auth_list,
            LB_ADDSTRING,
            Some(WPARAM(0)),
            Some(LPARAM(wide.as_ptr() as isize)),
        );
    }
}

unsafe fn open_or_focus_settings(main_hwnd: HWND, state: &mut ControlWndState) {
    if let Some(sh) = state.settings_hwnd {
        let _ = ShowWindow(sh, SW_SHOW);
        let _ = SetForegroundWindow(sh);
        let _ = PostMessageW(Some(sh), WM_NN_REFRESH_UI, WPARAM(0), LPARAM(0));
        return;
    }

    let hinst = GetModuleHandleW(None).unwrap_or_default();
    let cls = to_wide_z("NNRemoteSettingsClass");
    let lang = state.prefs.lock().unwrap_or_else(|e| e.into_inner()).lang;
    let title = to_wide_z(i18n::t(lang, "settings.title"));
    let s_state = Box::new(SettingsWndState {
        main_hwnd,
        widgets: None,
        snapshot: Arc::clone(&state.snapshot),
        prefs: Arc::clone(&state.prefs),
        on_command: Arc::clone(&state.on_command),
        font_body: create_ui_font(-14, 400),
        font_title: create_ui_font(-15, 600),
        palette: FluentPalette::new(state.palette.dark),
    });
    let s_ptr = Box::into_raw(s_state);
    if let Ok(sh) = CreateWindowExW(
        Default::default(),
        PCWSTR(cls.as_ptr()),
        PCWSTR(title.as_ptr()),
        WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        SETTINGS_WIN_W,
        SETTINGS_WIN_H,
        Some(main_hwnd),
        None,
        Some(hinst.into()),
        Some(s_ptr as *const c_void),
    ) {
        apply_win11_chrome(sh, state.palette.dark);
        state.settings_hwnd = Some(sh);
        let _ = ShowWindow(sh, SW_SHOW);
        let _ = SetForegroundWindow(sh);
        let _ = PostMessageW(Some(sh), WM_NN_REFRESH_UI, WPARAM(0), LPARAM(0));
    } else {
        let _ = Box::from_raw(s_ptr);
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        let state = &mut *(cs.lpCreateParams as *mut SettingsWndState);
        let prefs = state.prefs.lock().unwrap_or_else(|e| e.into_inner()).clone();
        state.widgets = Some(build_settings_layout(
            hwnd,
            state.font_body,
            state.font_title,
            &prefs,
        ));
        return LRESULT(0);
    }

    let ptr_val = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if ptr_val == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *(ptr_val as *mut SettingsWndState);

    match msg {
        WM_NN_REFRESH_UI => {
            if let Some(ref w) = state.widgets {
                let snap = state.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let lang = state.prefs.lock().unwrap_or_else(|e| e.into_inner()).lang;
                apply_snapshot_to_settings(w, &snap, lang);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            FillRect(hdc, &rc, state.palette.canvas_brush);
            draw_fluent_card(hdc, SET_CARD_NET, &state.palette);
            draw_fluent_card(hdc, SET_CARD_EXP, &state.palette);
            draw_fluent_card(hdc, SET_CARD_SEC, &state.palette);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut c_void);
            let ctrl = HWND(lparam.0 as *mut c_void);
            SetBkMode(hdc, TRANSPARENT);
            let muted = state
                .widgets
                .as_ref()
                .map(|w| w.is_muted_static(ctrl))
                .unwrap_or(false);
            SetTextColor(
                hdc,
                if muted {
                    state.palette.text_muted
                } else {
                    state.palette.text_primary
                },
            );
            SetBkColor(hdc, state.palette.card_color);
            LRESULT(state.palette.card_brush.0 as isize)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let notify = (wparam.0 >> 16) & 0xFFFF;
            if let Some(ref w) = state.widgets {
                match id {
                    ID_SET_POLICY_COMBO if notify == CBN_SELCHANGE as usize => {
                        let pol = selected_policy(w.policy_combo);
                        state.prefs.lock().unwrap_or_else(|e| e.into_inner()).policy = pol;
                        let _ = PostMessageW(
                            Some(state.main_hwnd),
                            WM_NN_REFRESH_UI,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    ID_SET_RELAY_EDIT if notify == EN_CHANGE as usize => {
                        let txt = get_edit_text(w.relay_edit).trim().to_string();
                        state.prefs.lock().unwrap_or_else(|e| e.into_inner()).relay_url = txt;
                    }
                    ID_SET_PORT_EDIT if notify == EN_CHANGE as usize => {
                        let port = get_edit_text(w.port_edit).trim().parse::<u16>().unwrap_or(0);
                        state.prefs.lock().unwrap_or_else(|e| e.into_inner()).udp_port = port;
                    }
                    ID_SET_CLIPBOARD_CHECK => {
                        let v = is_checked(w.clipboard_check);
                        state.prefs.lock().unwrap_or_else(|e| e.into_inner()).clipboard_sync = v;
                        (state.on_command)(UiCommand::SetClipboardSync(v));
                    }
                    ID_SET_AUDIO_CHECK => {
                        let v = is_checked(w.audio_check);
                        state.prefs.lock().unwrap_or_else(|e| e.into_inner()).audio_enabled = v;
                        (state.on_command)(UiCommand::SetAudioEnabled(v));
                    }
                    ID_SET_AUTO_RECONNECT_CHECK => {
                        let v = is_checked(w.auto_reconnect_check);
                        state.prefs.lock().unwrap_or_else(|e| e.into_inner()).auto_reconnect = v;
                        (state.on_command)(UiCommand::SetAutoReconnect(v));
                    }
                    ID_SET_LANG_COMBO if notify == CBN_SELCHANGE as usize => {
                        let sel = SendMessageW(
                            w.lang_combo,
                            CB_GETCURSEL,
                            Some(WPARAM(0)),
                            Some(LPARAM(0)),
                        )
                        .0
                        .max(0) as usize;
                        let next_pref = WinLangPref::from_index(sel);
                        let next_lang = next_pref.resolve();
                        i18n::save_lang_pref(next_pref);
                        let prefs_snap = {
                            let mut guard = state.prefs.lock().unwrap_or_else(|e| e.into_inner());
                            guard.lang_pref = next_pref;
                            guard.lang = next_lang;
                            guard.clone()
                        };
                        apply_language_to_settings(hwnd, w, &prefs_snap);
                        let snap = state.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        apply_snapshot_to_settings(w, &snap, next_lang);
                        let _ = PostMessageW(
                            Some(state.main_hwnd),
                            WM_NN_LANG_CHANGED,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    ID_SET_AUTOLOGIN_CHECK => {
                        let v = is_checked(w.autologin_check);
                        state.prefs.lock().unwrap_or_else(|e| e.into_inner()).autologin = v;
                        let _ = autostart::set_login_autostart_enabled(v);
                        (state.on_command)(UiCommand::SetAutoStartHost(v));
                    }
                    ID_SET_UAC_SERVICE_BTN => {
                        autostart::request_elevated_service_install();
                    }
                    ID_SET_RES_MODE_COMBO
                    | ID_SET_VIEW_MODE_COMBO
                    | ID_SET_FPS_COMBO
                    | ID_SET_BITRATE_COMBO
                        if notify == CBN_SELCHANGE as usize =>
                    {
                        let res_idx = SendMessageW(
                            w.res_mode_combo,
                            CB_GETCURSEL,
                            Some(WPARAM(0)),
                            Some(LPARAM(0)),
                        )
                        .0;
                        let view_idx = SendMessageW(
                            w.view_mode_combo,
                            CB_GETCURSEL,
                            Some(WPARAM(0)),
                            Some(LPARAM(0)),
                        )
                        .0;
                        let fps_idx = SendMessageW(
                            w.fps_combo,
                            CB_GETCURSEL,
                            Some(WPARAM(0)),
                            Some(LPARAM(0)),
                        )
                        .0;
                        let br_idx = SendMessageW(
                            w.bitrate_combo,
                            CB_GETCURSEL,
                            Some(WPARAM(0)),
                            Some(LPARAM(0)),
                        )
                        .0;
                        let res_mode = match res_idx {
                            1 => WinResolutionMode::MatchClient,
                            2 => WinResolutionMode::Preset1080p,
                            3 => WinResolutionMode::Preset1440p,
                            4 => WinResolutionMode::Preset4k,
                            _ => WinResolutionMode::KeepHost,
                        };
                        let view_mode = match view_idx {
                            1 => WinViewScaleMode::Fill,
                            2 => WinViewScaleMode::Original,
                            _ => WinViewScaleMode::Fit,
                        };
                        let fps = match fps_idx {
                            0 => 30,
                            2 => 120,
                            _ => 60,
                        };
                        let bitrate = match br_idx {
                            1 => 10,
                            2 => 20,
                            3 => 35,
                            4 => 50,
                            _ => 0,
                        };
                        let (restore, show_cur) = {
                            let mut g = state.prefs.lock().unwrap_or_else(|e| e.into_inner());
                            g.resolution_mode = res_mode;
                            g.view_scale_mode = view_mode;
                            g.target_fps = fps;
                            g.max_bitrate_mbps = bitrate;
                            (g.restore_display_on_disconnect, g.show_remote_cursor)
                        };
                        (state.on_command)(UiCommand::SetSessionDisplayPrefs {
                            resolution_mode: res_mode,
                            restore_on_disconnect: restore,
                            view_scale_mode: view_mode,
                            target_fps: fps,
                            max_bitrate_mbps: bitrate,
                            show_remote_cursor: show_cur,
                        });
                    }
                    ID_SET_RESTORE_DISP_CHECK => {
                        let v = is_checked(w.restore_disp_check);
                        let p = {
                            let mut g = state.prefs.lock().unwrap_or_else(|e| e.into_inner());
                            g.restore_display_on_disconnect = v;
                            g.clone()
                        };
                        (state.on_command)(UiCommand::SetSessionDisplayPrefs {
                            resolution_mode: p.resolution_mode,
                            restore_on_disconnect: p.restore_display_on_disconnect,
                            view_scale_mode: p.view_scale_mode,
                            target_fps: p.target_fps,
                            max_bitrate_mbps: p.max_bitrate_mbps,
                            show_remote_cursor: p.show_remote_cursor,
                        });
                    }
                    ID_SET_HUD_MODE_COMBO if notify == CBN_SELCHANGE as usize => {
                        let sel = SendMessageW(
                            w.hud_mode_combo,
                            CB_GETCURSEL,
                            Some(WPARAM(0)),
                            Some(LPARAM(0)),
                        )
                        .0;
                        let mode = WinStatsOverlayMode::from_u8(sel.max(0) as u8);
                        state
                            .prefs
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .stats_overlay_mode = mode;
                        (state.on_command)(UiCommand::SetStatsOverlayPrefs {
                            mode,
                            position: crate::types::WinStatsOverlayPosition::TopCenter,
                            opacity_pct: 80,
                        });
                    }
                    ID_SET_AUTO_UPDATE_CHECK => {
                        let v = is_checked(w.auto_update_check);
                        state
                            .prefs
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .auto_check_updates = v;
                        let snap =
                            state.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        (state.on_command)(UiCommand::SetAutoUpdatePrefs {
                            auto_check: v,
                            frequency: snap.update_frequency,
                            auto_download: snap.auto_download_updates,
                            custom_mirror: snap.custom_update_mirror,
                        });
                    }
                    ID_SET_CHECK_UPDATE_BTN => {
                        let avail = state
                            .snapshot
                            .lock()
                            .map(|s| s.update_status.update_available)
                            .unwrap_or(false);
                        if avail {
                            (state.on_command)(UiCommand::DownloadAndInstallUpdate);
                        } else {
                            (state.on_command)(UiCommand::CheckUpdates {
                                user_initiated: true,
                            });
                        }
                    }
                    ID_SET_HOST_REVOKE_BTN => {
                        let idx = SendMessageW(
                            w.host_auth_list,
                            LB_GETCURSEL,
                            Some(WPARAM(0)),
                            Some(LPARAM(0)),
                        )
                        .0;
                        if idx >= 0 {
                            let snap =
                                state.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
                            if let Some(item) = snap.authorized_controllers.get(idx as usize) {
                                (state.on_command)(UiCommand::RevokeController {
                                    controller_id: item.controller_id.clone(),
                                });
                            }
                        }
                    }
                    ID_SET_HOST_REFRESH_WIN_BTN => {
                        (state.on_command)(UiCommand::RefreshHostWindows);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let boxed = Box::from_raw(ptr_val as *mut SettingsWndState);
            if !boxed.font_body.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(boxed.font_body.0));
            }
            if !boxed.font_title.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(boxed.font_title.0));
            }
            boxed.palette.dispose();
            drop(boxed);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn control_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        let state = &mut *(cs.lpCreateParams as *mut ControlWndState);
        let prefs = state.prefs.lock().unwrap_or_else(|e| e.into_inner()).clone();
        state.widgets = Some(build_main_layout(
            hwnd,
            state.font_body,
            state.font_title,
            state.font_small,
            &prefs,
        ));
        state.tray_added = add_tray_icon(hwnd);
        return LRESULT(0);
    }

    let ptr_val = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if ptr_val == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *(ptr_val as *mut ControlWndState);

    match msg {
        WM_NN_REFRESH_UI => {
            if let Some(ref w) = state.widgets {
                let snap = state.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let prefs = state.prefs.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if snap.current_ticket != state.cached_qr_ticket {
                    state.cached_qr_ticket = snap.current_ticket.clone();
                    state.cached_qr = QrMatrix::encode_text(&state.cached_qr_ticket);
                    let qr_rect = RECT {
                        left: QR_BOX_X - 2,
                        top: QR_BOX_Y - 2,
                        right: QR_BOX_X + QR_BOX_SIZE + 2,
                        bottom: QR_BOX_Y + QR_BOX_SIZE + 2,
                    };
                    let _ = InvalidateRect(Some(hwnd), Some(&qr_rect), true);
                }
                apply_snapshot_to_main(
                    hwnd,
                    state.tray_added,
                    w,
                    &snap,
                    &prefs,
                    &mut state.cached_scale_sig,
                    &mut state.cached_res_sig,
                );
                if let Some(sh) = state.settings_hwnd {
                    let _ = PostMessageW(Some(sh), WM_NN_REFRESH_UI, WPARAM(0), LPARAM(0));
                }
            }
            LRESULT(0)
        }
        WM_NN_LANG_CHANGED => {
            if let Some(ref w) = state.widgets {
                let snap = state.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let prefs = state.prefs.lock().unwrap_or_else(|e| e.into_inner()).clone();
                apply_language_to_main(hwnd, w, &prefs);
                apply_snapshot_to_main(
                    hwnd,
                    state.tray_added,
                    w,
                    &snap,
                    &prefs,
                    &mut state.cached_scale_sig,
                    &mut state.cached_res_sig,
                );
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            FillRect(hdc, &rc, state.palette.canvas_brush);

            // 左右双 Fluent 卡片
            draw_fluent_card(hdc, LEFT_CARD, &state.palette);
            draw_fluent_card(hdc, RIGHT_CARD, &state.palette);

            // 居中纯白二维码承载框（含 1px 柔和边框与 4 模块静区，整数像素锐利渲染）
            let white = HBRUSH(GetStockObject(WHITE_BRUSH).0);
            let black = HBRUSH(GetStockObject(BLACK_BRUSH).0);
            let old_brush = SelectObject(hdc, HGDIOBJ(white.0));
            let old_pen = SelectObject(hdc, HGDIOBJ(state.palette.border_pen.0));
            let _ = RoundRect(
                hdc,
                QR_BOX_X,
                QR_BOX_Y,
                QR_BOX_X + QR_BOX_SIZE,
                QR_BOX_Y + QR_BOX_SIZE,
                12,
                12,
            );
            let _ = SelectObject(hdc, old_brush);
            let _ = SelectObject(hdc, old_pen);

            if let Some(ref qr) = state.cached_qr {
                let quiet = 4usize;
                let total_modules = qr.size + quiet * 2;
                let cell = ((QR_BOX_SIZE as usize) / total_modules).max(1) as i32;
                let draw_span = cell * (total_modules as i32);
                let ox = QR_BOX_X + (QR_BOX_SIZE - draw_span) / 2 + cell * (quiet as i32);
                let oy = QR_BOX_Y + (QR_BOX_SIZE - draw_span) / 2 + cell * (quiet as i32);
                for y in 0..qr.size {
                    for x in 0..qr.size {
                        if qr.is_dark(x, y) {
                            let mod_rc = RECT {
                                left: ox + (x as i32) * cell,
                                top: oy + (y as i32) * cell,
                                right: ox + ((x as i32) + 1) * cell,
                                bottom: oy + ((y as i32) + 1) * cell,
                            };
                            FillRect(hdc, &mod_rc, black);
                        }
                    }
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut c_void);
            let ctrl = HWND(lparam.0 as *mut c_void);
            SetBkMode(hdc, TRANSPARENT);
            let (on_canvas, muted) = state
                .widgets
                .as_ref()
                .map(|w| (w.is_canvas_static(ctrl), w.is_muted_static(ctrl)))
                .unwrap_or((true, false));
            SetTextColor(
                hdc,
                if muted {
                    state.palette.text_muted
                } else {
                    state.palette.text_primary
                },
            );
            if on_canvas {
                SetBkColor(hdc, state.palette.canvas_color);
                LRESULT(state.palette.canvas_brush.0 as isize)
            } else {
                SetBkColor(hdc, state.palette.card_color);
                LRESULT(state.palette.card_brush.0 as isize)
            }
        }
        WM_NN_TRAY_ICON => {
            let ev = lparam.0 as u32;
            if ev == WM_LBUTTONDBLCLK {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
            } else if ev == WM_RBUTTONUP {
                let lang = state.prefs.lock().unwrap_or_else(|e| e.into_inner()).lang;
                show_tray_menu(hwnd, lang);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let notify = (wparam.0 >> 16) & 0xFFFF;
            if id == ID_OPEN_SETTINGS_BTN {
                open_or_focus_settings(hwnd, state);
                return LRESULT(0);
            }
            if let Some(ref w) = state.widgets {
                let snap = state.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let prefs = state.prefs.lock().unwrap_or_else(|e| e.into_inner()).clone();
                match id {
                    ID_UPDATE_ACTION_BTN => {
                        if snap.update_status.update_available {
                            (state.on_command)(UiCommand::DownloadAndInstallUpdate);
                        } else {
                            (state.on_command)(UiCommand::CheckUpdates {
                                user_initiated: true,
                            });
                        }
                    }
                    ID_HOST_KICK_PEER_BTN => {
                        if let Some(first) = snap.active_host_sessions.first() {
                            (state.on_command)(UiCommand::DisconnectHostSession {
                                session_id: first.session_id,
                            });
                        }
                    }
                    ID_CTRL_SEND_FILE_BTN => {
                        if let Some(path) = autostart::pick_file_dialog(hwnd) {
                            (state.on_command)(UiCommand::SendFile { path });
                        }
                    }
                    ID_CTRL_SCALE_COMBO if notify == CBN_SELCHANGE as usize => {
                        let sel = SendMessageW(
                            w.ctrl_scale_combo,
                            CB_GETCURSEL,
                            Some(WPARAM(0)),
                            Some(LPARAM(0)),
                        )
                        .0;
                        if sel >= 0 {
                            if let Some(&scale_pct) = snap
                                .remote_display_scale
                                .supported_scales_pct
                                .get(sel as usize)
                            {
                                if scale_pct != snap.remote_display_scale.current_scale_pct {
                                    (state.on_command)(UiCommand::SetRemoteDisplayScale {
                                        display_index: snap.remote_display_scale.display_index,
                                        scale_pct,
                                    });
                                }
                            }
                        }
                    }
                    ID_CTRL_RES_COMBO if notify == CBN_SELCHANGE as usize => {
                        let sel = SendMessageW(
                            w.ctrl_res_combo,
                            CB_GETCURSEL,
                            Some(WPARAM(0)),
                            Some(LPARAM(0)),
                        )
                        .0;
                        if sel == 1 {
                            (state.on_command)(UiCommand::MatchClientResolution);
                        } else if sel == 2 {
                            (state.on_command)(UiCommand::SetRemoteDisplayMode {
                                display_index: snap.remote_display_modes.display_index,
                                width: 0,
                                height: 0,
                                refresh_hz: 0,
                                restore_on_disconnect: prefs.restore_display_on_disconnect,
                            });
                        } else if sel >= 3 {
                            if let Some(m) = snap.remote_display_modes.modes.get((sel - 3) as usize)
                            {
                                (state.on_command)(UiCommand::SetRemoteDisplayMode {
                                    display_index: snap.remote_display_modes.display_index,
                                    width: m.width,
                                    height: m.height,
                                    refresh_hz: m.refresh_hz,
                                    restore_on_disconnect: prefs.restore_display_on_disconnect,
                                });
                            }
                        }
                    }
                    ID_OPEN_DOWNLOADS_BTN => {
                        let dl = std::env::var_os("USERPROFILE")
                            .map(std::path::PathBuf::from)
                            .unwrap_or_else(std::env::temp_dir)
                            .join("Downloads")
                            .join("NNRemote");
                        let _ = std::fs::create_dir_all(&dl);
                        autostart::open_url_or_path(&dl.to_string_lossy());
                    }
                    ID_TRAY_OPEN => {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                        let _ = SetForegroundWindow(hwnd);
                    }
                    ID_TRAY_COPY_TICKET => {
                        if !snap.current_ticket.is_empty() {
                            let _ = clipboard::write_clipboard_text(&snap.current_ticket);
                        }
                    }
                    ID_TRAY_QUIT => {
                        state.force_quit = true;
                        (state.on_command)(UiCommand::Shutdown);
                        let _ = DestroyWindow(hwnd);
                    }
                    ID_HOST_TOGGLE_BTN => {
                        if snap.host_running {
                            (state.on_command)(UiCommand::StopHost);
                        } else {
                            (state.on_command)(UiCommand::StartHost {
                                policy: prefs.policy,
                                relay_url: prefs.relay_url.clone(),
                                udp_port: prefs.udp_port,
                                read_only: is_checked(w.host_readonly_check),
                                clipboard_sync: prefs.clipboard_sync,
                            });
                        }
                    }
                    ID_HOST_READONLY_CHECK => {
                        if snap.host_running {
                            (state.on_command)(UiCommand::ReissueTicket {
                                read_only: is_checked(w.host_readonly_check),
                            });
                        }
                    }
                    ID_HOST_REISSUE_BTN => {
                        (state.on_command)(UiCommand::ReissueTicket {
                            read_only: is_checked(w.host_readonly_check),
                        });
                    }
                    ID_HOST_COPY_TICKET_BTN => {
                        if !snap.current_ticket.is_empty() {
                            let _ = clipboard::write_clipboard_text(&snap.current_ticket);
                            set_text(
                                w.status_label,
                                &format!(
                                    "{} {}",
                                    i18n::t(prefs.lang, "status.prefix"),
                                    i18n::t(prefs.lang, "status.copied")
                                ),
                            );
                        }
                    }
                    ID_CTRL_PASTE_BTN => {
                        if let Some(txt) = clipboard::read_clipboard_text() {
                            let trimmed = txt.trim();
                            if !trimmed.is_empty() {
                                set_text(w.ctrl_ticket_edit, trimmed);
                            }
                        }
                    }
                    ID_CTRL_CONNECT_BTN => {
                        let ticket = get_edit_text(w.ctrl_ticket_edit).trim().to_string();
                        if !ticket.is_empty() {
                            (state.on_command)(UiCommand::ConnectWithTicket {
                                policy: prefs.policy,
                                relay_url: prefs.relay_url.clone(),
                                ticket,
                                clipboard_sync: prefs.clipboard_sync,
                            });
                        }
                    }
                    ID_CTRL_RECONNECT_BTN => {
                        let idx = SendMessageW(
                            w.ctrl_saved_list,
                            LB_GETCURSEL,
                            Some(WPARAM(0)),
                            Some(LPARAM(0)),
                        )
                        .0;
                        if idx >= 0 {
                            if let Some(host) = snap.known_hosts.get(idx as usize) {
                                (state.on_command)(UiCommand::ConnectPersisted {
                                    policy: prefs.policy,
                                    relay_url: prefs.relay_url.clone(),
                                    host_id: host.host_id.clone(),
                                    clipboard_sync: prefs.clipboard_sync,
                                });
                            }
                        }
                    }
                    ID_CTRL_DISCONNECT_BTN => {
                        (state.on_command)(UiCommand::DisconnectController);
                    }
                    ID_CTRL_REFRESH_WIN_BTN => {
                        (state.on_command)(UiCommand::RefreshRemoteWindows);
                    }
                    ID_CTRL_OPEN_WIN_BTN => {
                        let idx = SendMessageW(
                            w.ctrl_win_list,
                            LB_GETCURSEL,
                            Some(WPARAM(0)),
                            Some(LPARAM(0)),
                        )
                        .0;
                        if idx >= 0 {
                            if let Some(rw) = snap.remote_windows.get(idx as usize) {
                                (state.on_command)(UiCommand::OpenRemoteWindow {
                                    window_id: rw.window_id,
                                    title: rw.title.clone(),
                                    width: rw.width,
                                    height: rw.height,
                                });
                            }
                        }
                    }
                    ID_CTRL_OPEN_DISPLAY_BTN => {
                        (state.on_command)(UiCommand::OpenFullDisplay);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let host_running = state
                .snapshot
                .lock()
                .map(|s| s.host_running)
                .unwrap_or(false);
            if host_running && state.tray_added && !state.force_quit {
                let _ = ShowWindow(hwnd, SW_HIDE);
                if let Some(ref w) = state.widgets {
                    let lang = state.prefs.lock().unwrap_or_else(|e| e.into_inner()).lang;
                    set_text(
                        w.status_label,
                        &format!(
                            "{} {}",
                            i18n::t(lang, "status.prefix"),
                            i18n::t(lang, "status.tray_hint")
                        ),
                    );
                }
                return LRESULT(0);
            }
            (state.on_command)(UiCommand::Shutdown);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(sh) = state.settings_hwnd.take() {
                let _ = DestroyWindow(sh);
            }
            if state.tray_added {
                remove_tray_icon(hwnd);
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let boxed = Box::from_raw(ptr_val as *mut ControlWndState);
            if !boxed.font_body.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(boxed.font_body.0));
            }
            if !boxed.font_title.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(boxed.font_title.0));
            }
            if !boxed.font_small.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(boxed.font_small.0));
            }
            boxed.palette.dispose();
            drop(boxed);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
