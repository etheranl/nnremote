//! Native Win32 control centre. The idle, sharing and controller states share one
//! view model with the engine. Only actions applicable to the current state are shown.

mod style;
mod widgets;

use crate::control_layout::{Cards, HomeMode, Metrics, HOME_MIN, HOME_SIZE, SETTINGS_SIZE};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Arc, Mutex};
use style::Fonts;
use widgets::*;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMSBT_MAINWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, FillRect, GetStockObject,
    InvalidateRect, SetBkColor, SetBkMode, SetTextColor, BLACK_BRUSH, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, FF_SWISS, HBRUSH, HDC, HFONT, HGDIOBJ,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, IsWindowEnabled, SetFocus, VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, LoadCursorW, LoadIconW, PostMessageW, PostQuitMessage,
    RegisterClassW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowTextW,
    ShowWindow, TrackPopupMenu, TranslateMessage, BM_GETCHECK, BM_SETCHECK, CBN_SELCHANGE,
    CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CREATESTRUCTW,
    CW_USEDEFAULT, EN_CHANGE, ES_AUTOHSCROLL, ES_READONLY, GWLP_USERDATA, HICON, HMENU, IDC_ARROW,
    LBS_NOTIFY, LB_GETCURSEL, MF_SEPARATOR, MF_STRING, MSG, SW_HIDE, SW_RESTORE, SW_SHOW,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE,
    WM_CTLCOLORBTN, WM_CTLCOLORSTATIC, WM_DESTROY, WM_LBUTTONDBLCLK, WM_PAINT, WM_RBUTTONUP,
    WM_SETFONT, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_OVERLAPPEDWINDOW, WS_SYSMENU,
    WS_TABSTOP, WS_VSCROLL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetDlgCtrlID, GetDlgItem, IsDialogMessageW, SetWindowPos, EN_KILLFOCUS,
    EN_SETFOCUS, GA_ROOT, LBN_DBLCLK, LBN_SELCHANGE, MINMAXINFO, SWP_NOACTIVATE, SWP_NOZORDER,
    WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_KEYDOWN, WM_SETTINGCHANGE, WM_SIZE, WM_THEMECHANGED, WS_CLIPCHILDREN,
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

const ID_HOST_STATE: usize = 200;
const ID_HOST_TOGGLE_BTN: usize = 201;
const ID_HOST_READONLY_CHECK: usize = 202;
const ID_HOST_REISSUE_BTN: usize = 203;
const ID_HOST_COPY_TICKET_BTN: usize = 204;
const ID_HOST_KICK_PEER_BTN: usize = 208;

const ID_CTRL_TICKET_EDIT: usize = 301;
const ID_CTRL_CONNECT_BTN: usize = 302;
const ID_CTRL_DISCONNECT_BTN: usize = 303;
const ID_CTRL_SAVED_LIST: usize = 304;
const ID_CTRL_RECONNECT_BTN: usize = 305;
const ID_CTRL_WIN_LIST: usize = 307;
const ID_CTRL_OPEN_WIN_BTN: usize = 308;
const ID_CTRL_OPEN_DISPLAY_BTN: usize = 309;
const ID_CTRL_REFRESH_WIN_BTN: usize = 310;
const ID_CTRL_SEND_FILE_BTN: usize = 311;
const ID_CTRL_PASTE_BTN: usize = 313;
const ID_CTRL_SCALE_COMBO: usize = 314;
const ID_CTRL_RES_COMBO: usize = 315;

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
const ID_SET_DOWNLOADS: usize = 524;
const ID_SET_CURSOR: usize = 522;
const ID_SET_READONLY: usize = 523;
const ID_PAGE_FIRST: usize = 530;
const ID_PAGE_LAST: usize = ID_PAGE_FIRST + PAGES.len() - 1;

// 系统托盘菜单 ID
const ID_TRAY_OPEN: usize = 9001;
const ID_TRAY_COPY_TICKET: usize = 9002;
const ID_TRAY_QUIT: usize = 9003;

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
    field_brush: HBRUSH,
}

impl FluentPalette {
    unsafe fn new(dark: bool) -> Self {
        let (canvas_color, card_color, text_primary, text_muted) = if dark {
            (
                rgb(32, 32, 34),
                rgb(44, 44, 46),
                rgb(244, 244, 246),
                rgb(180, 180, 188),
            )
        } else {
            (
                rgb(237, 237, 240),
                rgb(250, 250, 251),
                rgb(30, 30, 33),
                rgb(103, 103, 111),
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
            field_brush: CreateSolidBrush(if dark {
                rgb(37, 37, 40)
            } else {
                rgb(255, 255, 255)
            }),
        }
    }

    unsafe fn dispose(&self) {
        if !self.canvas_brush.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(self.canvas_brush.0));
        }
        if !self.card_brush.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(self.card_brush.0));
        }
        if !self.field_brush.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(self.field_brush.0));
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

unsafe fn create_ui_font(height: i32, weight: i32, face: &str) -> HFONT {
    let font_name = to_wide_z(face);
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

/// 主窗口与设置弹窗之间共享的偏好状态（线程/跨窗口安全，无别名可变借用）。
#[derive(Clone)]
struct SharedPrefs {
    read_only: bool,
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
    prefer_444: bool,
    prefer_hdr: bool,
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
            144 => 3,
            _ => 1,
        }
    }

    fn bitrate_index(&self) -> usize {
        match self.max_bitrate_mbps {
            20 => 1,
            50 => 2,
            100 => 3,
            200 => 4,
            500 => 5,
            _ => 0,
        }
    }
    fn policy_index(&self) -> usize {
        match self.policy {
            WinPolicyKind::Auto => 0,
            WinPolicyKind::PublicP2P => 1,
            WinPolicyKind::LanOnly => 2,
            WinPolicyKind::TailnetOnly => 3,
            WinPolicyKind::LanAndTailnet => 4,
            WinPolicyKind::AllowSelfHostedWan => 5,
        }
    }

    fn policy_label_key(&self) -> &'static str {
        match self.policy {
            WinPolicyKind::Auto => "policy.auto",
            WinPolicyKind::PublicP2P => "policy.public_p2p",
            WinPolicyKind::LanOnly => "policy.lan_only",
            WinPolicyKind::TailnetOnly => "policy.tailnet",
            WinPolicyKind::LanAndTailnet => "policy.lan_tailnet",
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
    host_title: HWND,
    host_intro: HWND,
    host_ticket_preview: HWND,
    host_nat_label: HWND,
    host_active_peer_lbl: HWND,
    host_kick_peer_btn: HWND,

    ctrl_header: HWND,
    ctrl_disconnect_btn: HWND,
    ctrl_intro: HWND,
    ctrl_hint: HWND,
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
            || h == self.host_intro
            || h == self.host_ticket_preview
            || h == self.host_nat_label
            || h == self.ctrl_hint
            || h == self.ctrl_path_label
            || h == self.ctrl_scale_lbl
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
    fonts: Fonts,
    metrics: Metrics,
    mode: HomeMode,
    lang: WinLang,
    custom_policy: bool,
    palette: FluentPalette,
    back_buffer: style::BackBuffer,
    wordmark: style::BrandWordmarkCache,
    app_icon: HICON,
    settings_hwnd: Option<HWND>,
    tray_added: bool,
    force_quit: bool,
}

struct SettingsWidgets {
    tabs: [HWND; 5],
    title: HWND,
    network_hint: HWND,
    cursor: HWND,
    readonly: HWND,
    downloads: HWND,
    policy_lbl: HWND,
    policy_combo: HWND,
    relay_lbl: HWND,
    relay_edit: HWND,
    port_lbl: HWND,
    port_edit: HWND,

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

    host_id_lbl: HWND,
    host_id_edit: HWND,
    host_auth_lbl: HWND,
    host_auth_list: HWND,
    host_revoke_btn: HWND,
    host_refresh_win_btn: HWND,
}

impl SettingsWidgets {
    fn is_muted_static(&self, h: HWND) -> bool {
        h == self.network_hint
            || h == self.policy_lbl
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
    fonts: Fonts,
    metrics: Metrics,
    page: usize,
    palette: FluentPalette,
    back_buffer: style::BackBuffer,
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
    let initial_policy = initial_snapshot.policy.unwrap_or(WinPolicyKind::Auto);
    let initial_relay = initial_snapshot.relay_url.clone();
    let initial_clipboard = initial_snapshot.clipboard_sync;
    let initial_audio = initial_snapshot.audio_enabled;
    let initial_reconnect = initial_snapshot.auto_reconnect;
    let mode = HomeMode::from_snapshot(&initial_snapshot);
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
    let initial_prefer_444 = initial_snapshot.prefer_444;
    let initial_prefer_hdr = initial_snapshot.prefer_hdr;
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
        let _drawing = style::DrawingSession::start();
        let dpi = GetDpiForSystem();
        let dark = is_windows_dark_mode();
        let palette = FluentPalette::new(dark);

        let app_icon = style::app_icon();
        let class_name = to_wide_z("NNRemoteControlCenterClass");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(control_wnd_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: app_icon,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let settings_cls = to_wide_z("NNRemoteSettingsClass");
        let swc = WNDCLASSW {
            lpfnWndProc: Some(settings_wnd_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: app_icon,
            lpszClassName: PCWSTR(settings_cls.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&swc);

        let lang_pref = i18n::load_lang_pref();
        let lang = lang_pref.resolve();
        let prefs = Arc::new(Mutex::new(SharedPrefs {
            policy: initial_policy,
            relay_url: initial_relay,
            read_only: false,
            udp_port: initial_udp_port,
            clipboard_sync: initial_clipboard,
            audio_enabled: initial_audio,
            auto_reconnect: initial_reconnect,
            autologin: autostart::is_login_autostart_enabled(),
            resolution_mode: initial_res_mode,
            restore_display_on_disconnect: initial_restore_disp,
            view_scale_mode: initial_view_mode,
            target_fps: initial_fps,
            max_bitrate_mbps: initial_bitrate,
            show_remote_cursor: initial_show_cursor,
            prefer_444: initial_prefer_444,
            prefer_hdr: initial_prefer_hdr,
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
            fonts: Fonts::new(dpi as i32, lang),
            metrics: Metrics::default(),
            mode,
            lang,
            custom_policy: initial_policy != WinPolicyKind::Auto,
            palette,
            back_buffer: style::BackBuffer::default(),
            wordmark: style::BrandWordmarkCache::default(),
            app_icon,
            settings_hwnd: None,
            tray_added: false,
            force_quit: false,
        });
        let state_ptr = Box::into_raw(state);

        let title = to_wide_z(i18n::t(lang, "window.title"));
        let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
        let (width, height) = style::outer_size(HWND::default(), HOME_SIZE, dpi, style);
        let hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            width,
            height,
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
            let owner = GetAncestor(msg.hwnd, GA_ROOT);
            let current = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ControlWndState;
            let settings = current.as_ref().and_then(|s| s.settings_hwnd);
            if owner == hwnd || settings == Some(owner) {
                if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_RETURN.0 as usize {
                    let id = GetDlgCtrlID(msg.hwnd) as usize;
                    let action = match id {
                        ID_CTRL_TICKET_EDIT => Some(ID_CTRL_CONNECT_BTN),
                        ID_CTRL_SAVED_LIST => Some(ID_CTRL_RECONNECT_BTN),
                        ID_CTRL_WIN_LIST => Some(ID_CTRL_OPEN_WIN_BTN),
                        _ => None,
                    };
                    if let Some(cmd) = action {
                        let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(cmd), LPARAM(0));
                        continue;
                    }
                }
                if msg.message == WM_KEYDOWN
                    && msg.wParam.0 == VK_ESCAPE.0 as usize
                    && settings == Some(owner)
                {
                    let _ = PostMessageW(Some(owner), WM_CLOSE, WPARAM(0), LPARAM(0));
                    continue;
                }
                if IsDialogMessageW(owner, &msg).as_bool() {
                    continue;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        *hwnd_raw.lock().unwrap_or_else(|e| e.into_inner()) = 0;
    }
    Ok(())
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
    if get_edit_text(hwnd) == s {
        return;
    }
    let w = to_wide_z(s);
    let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
}

unsafe fn set_enabled(hwnd: HWND, enable: bool) {
    if IsWindowEnabled(hwnd).as_bool() != enable {
        let _ = EnableWindow(hwnd, enable);
    }
}

unsafe fn is_checked(hwnd: HWND) -> bool {
    SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 == 1
}

unsafe fn selected_policy(combo: HWND) -> WinPolicyKind {
    match SendMessageW(combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 {
        1 => WinPolicyKind::PublicP2P,
        2 => WinPolicyKind::LanOnly,
        3 => WinPolicyKind::TailnetOnly,
        4 => WinPolicyKind::LanAndTailnet,
        5 => WinPolicyKind::AllowSelfHostedWan,
        _ => WinPolicyKind::Auto,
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
    set_text(w.host_title, i18n::t(lang, "host.idle_title"));
    set_text(w.host_intro, i18n::t(lang, "host.idle_hint"));
    set_text(w.host_kick_peer_btn, i18n::t(lang, "host.disconnect_peer"));
    set_text(w.ctrl_header, i18n::t(lang, "ctrl.header"));
    set_text(w.ctrl_disconnect_btn, i18n::t(lang, "ctrl.disconnect"));
    set_text(w.ctrl_intro, i18n::t(lang, "ctrl.hint"));
    set_text(w.ctrl_hint, i18n::t(lang, "ctrl.hint_saved"));
    placeholder(w, lang);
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
    for (tab, key) in w.tabs.iter().zip(PAGES) {
        set_text(*tab, i18n::t(lang, key));
    }
    set_text(w.network_hint, i18n::t(lang, "settings.network_hint"));
    set_text(w.cursor, i18n::t(lang, "settings.cursor"));
    set_text(w.readonly, i18n::t(lang, "settings.view_only"));
    set_text(w.downloads, i18n::t(lang, "ctrl.open_downloads"));
    set_text(w.policy_lbl, i18n::t(lang, "top.policy"));
    refill_combo(
        w.policy_combo,
        &[
            i18n::t(lang, "policy.auto"),
            i18n::t(lang, "policy.public_p2p"),
            i18n::t(lang, "policy.lan_only"),
            i18n::t(lang, "policy.tailnet"),
            i18n::t(lang, "policy.lan_tailnet"),
            i18n::t(lang, "policy.wan"),
        ],
        prefs.policy_index(),
    );
    set_text(w.relay_lbl, i18n::t(lang, "top.relay"));
    set_text(w.port_lbl, i18n::t(lang, "host.udp_port"));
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
    set_text(
        w.uac_svc_btn,
        i18n::t(
            lang,
            if autostart::is_process_elevated() {
                "top.uac_svc_ready"
            } else {
                "top.uac_svc"
            },
        ),
    );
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
            "20 Mbps",
            "50 Mbps",
            "100 Mbps",
            "200 Mbps",
            "500 Mbps",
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
        format!(
            "{} v{}",
            i18n::t(lang, "update.install"),
            snap.update_status.latest_version
        )
    } else {
        i18n::t(lang, "update.check").to_string()
    };
    set_text(w.update_action_btn, &upd_btn_label);
    set_enabled(
        w.update_action_btn,
        !snap.update_status.checking
            && !snap.update_status.downloading
            && !snap.update_status.verifying,
    );
    set_text(
        w.host_state_lbl,
        if snap.host_running {
            i18n::t(lang, "host.state_on")
        } else {
            i18n::t(lang, "host.state_off")
        },
    );
    set_enabled(w.host_toggle_btn, !snap.host_starting);
    set_text(
        w.host_toggle_btn,
        if snap.host_starting {
            i18n::t(lang, "host.starting")
        } else if snap.host_running {
            i18n::t(lang, "host.stop")
        } else {
            i18n::t(lang, "host.start")
        },
    );
    let preview = ticket_preview(snap);
    let expired = snap.host_running && preview.is_none();
    set_enabled(w.host_copy_btn, preview.is_some());
    set_enabled(w.host_reissue_btn, snap.host_running);
    set_text(w.host_ticket_preview, preview.as_deref().unwrap_or(""));
    set_text(
        w.host_title,
        i18n::t(
            lang,
            if expired {
                "host.expired"
            } else {
                "host.idle_title"
            },
        ),
    );
    set_text(
        w.host_intro,
        i18n::t(
            lang,
            if expired {
                "host.renew_hint"
            } else {
                "host.idle_hint"
            },
        ),
    );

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
        let short_name = peer_name.chars().take(24).collect::<String>();
        let active_text = format!(
            "{role_tag} · {short_name}{extra}\n{mode_tag}  {:.1} ms  ·  ↑{}",
            first.rtt_ms,
            format_bps_compact(first.tx_bps)
        );
        set_text(w.host_active_peer_lbl, &active_text);
        if tray_added {
            update_tray_tooltip(
                hwnd,
                &format!("NNRemote — {}", active_text.replace('\n', "  ")),
            );
        }
    } else {
        if tray_added {
            let tip = if snap.host_running {
                format!("NNRemote — {}", i18n::t(lang, "host.state_on"))
            } else {
                "NNRemote".to_string()
            };
            update_tray_tooltip(hwnd, &tip);
        }
    }

    set_enabled(
        w.ctrl_disconnect_btn,
        snap.controller_connected || snap.reconnecting,
    );
    set_enabled(w.ctrl_send_file_btn, snap.controller_connected);
    set_enabled(w.ctrl_open_display_btn, snap.controller_connected);
    set_enabled(w.ctrl_refresh_win_btn, snap.controller_connected);

    let scale_visible = snap.controller_connected
        && snap.remote_display_scale.supported
        && !snap.remote_display_scale.supported_scales_pct.is_empty();
    set_enabled(w.ctrl_scale_combo, scale_visible);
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
    set_enabled(w.ctrl_res_combo, res_visible);
    let next_res_sig = ResUiSignature {
        visible: res_visible,
        current_w: snap.remote_display_modes.current_width,
        current_h: snap.remote_display_modes.current_height,
        native_w: snap.remote_display_modes.native_width,
        native_h: snap.remote_display_modes.native_height,
        modes: snap
            .remote_display_modes
            .modes
            .iter()
            .take(12)
            .copied()
            .collect(),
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

    sync_rows(
        w.ctrl_saved_list,
        snap.known_hosts
            .iter()
            .map(|host| {
                format!(
                    "{}  ·  {}",
                    host.label,
                    host.host_id.chars().take(12).collect::<String>()
                )
            })
            .collect(),
    );
    sync_rows(
        w.ctrl_win_list,
        snap.remote_windows
            .iter()
            .map(|rw| {
                let tag = if rw.protected_content {
                    " [DRM]"
                } else if rw.minimized {
                    " [Min]"
                } else {
                    ""
                };
                format!("{}  ·  {}×{}{}", rw.title, rw.width, rw.height, tag)
            })
            .collect(),
    );
    refresh_selection(w, snap.controller_connected);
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
    } else if snap.controller_connecting {
        i18n::t(lang, "ctrl.connecting").to_owned()
    } else if snap.reconnecting {
        i18n::t(lang, "ctrl.reconnecting").to_string()
    } else {
        String::new()
    };
    set_text(w.ctrl_path_label, &path_str);
    set_text(w.status_label, &snap.status_text);
}

unsafe fn refresh_selection(w: &ControlWidgets, connected: bool) {
    let selected = |h| SendMessageW(h, LB_GETCURSEL, None, None).0 >= 0;
    set_enabled(w.ctrl_reconnect_btn, selected(w.ctrl_saved_list));
    set_enabled(w.ctrl_open_win_btn, connected && selected(w.ctrl_win_list));
}

unsafe fn apply_snapshot_to_settings(w: &SettingsWidgets, snap: &UiSnapshot, lang: WinLang) {
    set_text(w.host_id_edit, &snap.host_endpoint_id);
    set_enabled(w.port_edit, !snap.host_running);
    let net_text = if !snap.channel_summary.is_empty() {
        format!(
            "{}\r\n{}\r\n\r\n{}",
            i18n::t(lang, "channel.header"),
            snap.channel_summary,
            i18n::t(lang, "settings.network_hint")
        )
    } else {
        format!(
            "{}\r\n\r\n{}",
            i18n::t(lang, "channel.empty"),
            i18n::t(lang, "settings.network_hint")
        )
    };
    set_text(w.network_hint, &net_text);
    let upd_label = if snap.update_status.update_available {
        format!(
            "{} v{}",
            i18n::t(lang, "update.install"),
            snap.update_status.latest_version
        )
    } else {
        i18n::t(lang, "update.check").to_string()
    };
    set_text(w.check_update_btn, &upd_label);
    set_enabled(
        w.check_update_btn,
        !snap.update_status.checking
            && !snap.update_status.downloading
            && !snap.update_status.verifying,
    );
    // Show a build identifier even before checking for updates. Two builds can share a version.
    let build = option_env!("NNREMOTE_BUILD_ID")
        .or_else(|| option_env!("GITHUB_SHA").and_then(|sha| sha.get(..7)));
    let mut version = concat!("NNRemote v", env!("CARGO_PKG_VERSION")).to_string();
    if let Some(id) = build.filter(|s| !s.is_empty()) {
        version.push_str("  ·  ");
        version.push_str(id);
    }
    if !snap.update_status.status_message.is_empty() {
        version.push_str("\r\n\r\n");
        version.push_str(&snap.update_status.status_message);
    }
    set_text(w.update_status_lbl, &version);
    sync_rows(
        w.host_auth_list,
        snap.authorized_controllers
            .iter()
            .map(|c| {
                let key = if c.revoked {
                    "host.revoked_tag"
                } else {
                    "host.active_tag"
                };
                format!(
                    "{} {}  ·  {}",
                    i18n::t(lang, key),
                    c.label,
                    c.controller_id.chars().take(12).collect::<String>()
                )
            })
            .collect(),
    );
    set_enabled(
        w.host_revoke_btn,
        SendMessageW(w.host_auth_list, LB_GETCURSEL, None, None).0 >= 0,
    );
}

unsafe fn open_downloads() {
    let path = std::env::var_os("USERPROFILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Downloads")
        .join("NNRemote");
    let _ = std::fs::create_dir_all(&path);
    autostart::open_url_or_path(&path.to_string_lossy());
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
        fonts: Fonts::new(GetDpiForWindow(main_hwnd) as i32, lang),
        metrics: Metrics::default(),
        page: 0,
        palette: FluentPalette::new(state.palette.dark),
        back_buffer: style::BackBuffer::default(),
    });
    let s_ptr = Box::into_raw(s_state);
    let style = WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let (width, height) =
        style::outer_size(main_hwnd, SETTINGS_SIZE, GetDpiForWindow(main_hwnd), style);
    let mut rect = RECT::default();
    let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(main_hwnd, &mut rect);
    if let Ok(sh) = CreateWindowExW(
        Default::default(),
        PCWSTR(cls.as_ptr()),
        PCWSTR(title.as_ptr()),
        style,
        (rect.left + rect.right - width) / 2,
        (rect.top + rect.bottom - height) / 2,
        width,
        height,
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

unsafe fn dpi_change(hwnd: HWND, lparam: LPARAM) {
    let rc = &*(lparam.0 as *const RECT);
    let _ = SetWindowPos(
        hwnd,
        None,
        rc.left,
        rc.top,
        rc.right - rc.left,
        rc.bottom - rc.top,
        SWP_NOACTIVATE | SWP_NOZORDER,
    );
}

unsafe fn update_palette(hwnd: HWND, palette: &mut FluentPalette) -> bool {
    let dark = is_windows_dark_mode();
    if palette.dark == dark {
        return false;
    }
    palette.dispose();
    *palette = FluentPalette::new(dark);
    apply_win11_chrome(hwnd, dark);
    true
}

unsafe fn repaint(hwnd: HWND) {
    use windows::Win32::Graphics::Gdi::{
        RedrawWindow, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE,
    };
    let _ = RedrawWindow(
        Some(hwnd),
        None,
        None,
        RDW_ALLCHILDREN | RDW_INVALIDATE | RDW_ERASE | RDW_FRAME,
    );
}

unsafe fn refresh_main_theme(hwnd: HWND, s: &ControlWndState) {
    if let Some(w) = &s.widgets {
        s.palette.theme(&[
            w.ctrl_scale_combo,
            w.ctrl_res_combo,
            w.ctrl_saved_list,
            w.ctrl_win_list,
            w.host_readonly_check,
        ]);
    }
    repaint(hwnd);
}

unsafe fn refresh_settings_theme(hwnd: HWND, s: &SettingsWndState) {
    if let Some(w) = &s.widgets {
        s.palette.theme(&[
            w.policy_combo,
            w.lang_combo,
            w.res_mode_combo,
            w.view_mode_combo,
            w.fps_combo,
            w.bitrate_combo,
            w.hud_mode_combo,
            w.host_auth_list,
            w.cursor,
            w.readonly,
            w.clipboard_check,
            w.audio_check,
            w.auto_reconnect_check,
            w.autologin_check,
            w.restore_disp_check,
            w.auto_update_check,
        ]);
    }
    repaint(hwnd);
}

fn ticket_preview(snapshot: &UiSnapshot) -> Option<String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    crate::control_layout::code_preview(snapshot, now)
}

unsafe fn refresh_main(hwnd: HWND, state: &mut ControlWndState, force: bool) {
    let Some(w) = &state.widgets else {
        return;
    };
    let mut snap = state
        .snapshot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if ticket_preview(&snap).is_none() {
        snap.current_ticket.clear();
    }
    let prefs = state
        .prefs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mode = HomeMode::from_snapshot(&snap);
    let custom = prefs.policy != WinPolicyKind::Auto;
    let layout = force || state.mode != mode || custom != state.custom_policy;
    if force {
        apply_language_to_main(hwnd, w, &prefs);
    }
    if mode.connected && !state.mode.connected {
        set_text(w.ctrl_ticket_edit, "");
    }
    state.mode = mode;
    state.lang = prefs.lang;
    state.custom_policy = custom;
    if snap.current_ticket != state.cached_qr_ticket {
        state.cached_qr_ticket = snap.current_ticket.clone();
        state.cached_qr = QrMatrix::encode_text(&state.cached_qr_ticket);
        if !layout && state.metrics.width > 0 {
            let mut qr_rc = style::qr_box_rect(state.metrics, state.mode);
            qr_rc.left -= 2;
            qr_rc.top -= 2;
            qr_rc.right += 2;
            qr_rc.bottom += 2;
            let _ = InvalidateRect(Some(hwnd), Some(&qr_rc), false);
        }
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
    if layout {
        layout_home(hwnd, state);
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
        let prefs = state
            .prefs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        state.widgets = Some(build_settings_layout(hwnd, &prefs));
        layout_settings(hwnd, state);
        refresh_settings_theme(hwnd, state);
        return LRESULT(0);
    }

    let ptr_val = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if ptr_val == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *(ptr_val as *mut SettingsWndState);

    match msg {
        WM_SIZE => {
            layout_settings(hwnd, state);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            dpi_change(hwnd, lparam);
            layout_settings(hwnd, state);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_DRAWITEM if wparam.0 == ID_SET_HOST_AUTH_LIST => {
            style::list_item(lparam, state.metrics, &state.palette, &state.fonts)
        }
        WM_DRAWITEM => style::action(
            lparam,
            state.metrics,
            &state.palette,
            HomeMode::default(),
            Some(ID_PAGE_FIRST + state.page),
        ),
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            if update_palette(hwnd, &mut state.palette) {
                refresh_settings_theme(hwnd, state);
            }
            LRESULT(0)
        }
        WM_CTLCOLORLISTBOX
            if matches!(
                GetDlgCtrlID(HWND(lparam.0 as *mut c_void)) as usize,
                ID_CTRL_SAVED_LIST | ID_CTRL_WIN_LIST | ID_SET_HOST_AUTH_LIST
            ) =>
        {
            SetBkColor(HDC(wparam.0 as *mut c_void), state.palette.card_color);
            LRESULT(state.palette.card_brush.0 as isize)
        }
        WM_CTLCOLORBTN => {
            let ctrl = HWND(lparam.0 as *mut c_void);
            let id = GetDlgCtrlID(ctrl) as usize;
            LRESULT(style::button_bg_brush(id, &state.palette).0 as isize)
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => state.palette.field_color(wparam),
        WM_NN_REFRESH_UI => {
            if let Some(ref w) = state.widgets {
                let snap = state
                    .snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let lang = state.prefs.lock().unwrap_or_else(|e| e.into_inner()).lang;
                apply_snapshot_to_settings(w, &snap, lang);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let m = state.metrics;
            let palette = &state.palette;
            state
                .back_buffer
                .paint(hwnd, hdc, ps.rcPaint, palette.canvas_brush, |buf, _| {
                    style::card(buf, m, (184, 18, m.width - 202, m.height - 36), palette);
                });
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
                    ID_PAGE_FIRST..=ID_PAGE_LAST => {
                        let next_page = id - ID_PAGE_FIRST;
                        if state.page != next_page {
                            let prev_tab = w.tabs[state.page];
                            let next_tab = w.tabs[next_page];
                            state.page = next_page;
                            layout_settings(hwnd, state);
                            let _ = InvalidateRect(Some(prev_tab), None, false);
                            let _ = InvalidateRect(Some(next_tab), None, false);
                        }
                    }
                    ID_SET_DOWNLOADS => open_downloads(),
                    ID_SET_HOST_AUTH_LIST if notify == LBN_SELCHANGE as usize => {
                        set_enabled(
                            w.host_revoke_btn,
                            SendMessageW(w.host_auth_list, LB_GETCURSEL, None, None).0 >= 0,
                        );
                    }
                    ID_SET_READONLY => {
                        let checked = is_checked(w.readonly);
                        if let Ok(ctrl) =
                            GetDlgItem(Some(state.main_hwnd), ID_HOST_READONLY_CHECK as i32)
                        {
                            check(ctrl, checked);
                            let _ = PostMessageW(
                                Some(state.main_hwnd),
                                WM_COMMAND,
                                WPARAM(ID_HOST_READONLY_CHECK),
                                LPARAM(0),
                            );
                        }
                    }
                    ID_SET_POLICY_COMBO if notify == CBN_SELCHANGE as usize => {
                        let pol = selected_policy(w.policy_combo);
                        let relay = {
                            let mut g = state.prefs.lock().unwrap_or_else(|e| e.into_inner());
                            g.policy = pol;
                            g.relay_url.clone()
                        };
                        layout_settings(hwnd, state);
                        (state.on_command)(UiCommand::SwitchPolicy {
                            policy: pol,
                            relay_url: relay,
                        });
                        let _ = PostMessageW(
                            Some(state.main_hwnd),
                            WM_NN_REFRESH_UI,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    ID_SET_RELAY_EDIT if notify == EN_CHANGE as usize => {
                        let txt = get_edit_text(w.relay_edit).trim().to_string();
                        state
                            .prefs
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .relay_url = txt;
                    }
                    ID_SET_PORT_EDIT if notify == EN_CHANGE as usize => {
                        let port = get_edit_text(w.port_edit)
                            .trim()
                            .parse::<u16>()
                            .unwrap_or(0);
                        state
                            .prefs
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .udp_port = port;
                    }
                    ID_SET_CLIPBOARD_CHECK => {
                        let v = is_checked(w.clipboard_check);
                        state
                            .prefs
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clipboard_sync = v;
                        (state.on_command)(UiCommand::SetClipboardSync(v));
                    }
                    ID_SET_AUDIO_CHECK => {
                        let v = is_checked(w.audio_check);
                        state
                            .prefs
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .audio_enabled = v;
                        (state.on_command)(UiCommand::SetAudioEnabled(v));
                    }
                    ID_SET_AUTO_RECONNECT_CHECK => {
                        let v = is_checked(w.auto_reconnect_check);
                        state
                            .prefs
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .auto_reconnect = v;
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
                        let snap = state
                            .snapshot
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        apply_snapshot_to_settings(w, &snap, next_lang);
                        layout_settings(hwnd, state);
                        let _ = PostMessageW(
                            Some(state.main_hwnd),
                            WM_NN_LANG_CHANGED,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    ID_SET_AUTOLOGIN_CHECK => {
                        let v = is_checked(w.autologin_check);
                        state
                            .prefs
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .autologin = v;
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
                            3 => 144,
                            _ => 60,
                        };
                        let bitrate = match br_idx {
                            1 => 20,
                            2 => 50,
                            3 => 100,
                            4 => 200,
                            5 => 500,
                            _ => 0,
                        };
                        let (restore, show_cur, prefer_444, prefer_hdr) = {
                            let mut g = state.prefs.lock().unwrap_or_else(|e| e.into_inner());
                            g.resolution_mode = res_mode;
                            g.view_scale_mode = view_mode;
                            g.target_fps = fps;
                            g.max_bitrate_mbps = bitrate;
                            (
                                g.restore_display_on_disconnect,
                                g.show_remote_cursor,
                                g.prefer_444,
                                g.prefer_hdr,
                            )
                        };
                        (state.on_command)(UiCommand::SetSessionDisplayPrefs {
                            resolution_mode: res_mode,
                            restore_on_disconnect: restore,
                            view_scale_mode: view_mode,
                            target_fps: fps,
                            max_bitrate_mbps: bitrate,
                            show_remote_cursor: show_cur,
                            prefer_444,
                            prefer_hdr,
                        });
                    }
                    ID_SET_RESTORE_DISP_CHECK | ID_SET_CURSOR => {
                        let v = is_checked(w.restore_disp_check);
                        let p = {
                            let mut g = state.prefs.lock().unwrap_or_else(|e| e.into_inner());
                            g.restore_display_on_disconnect = v;
                            g.show_remote_cursor = is_checked(w.cursor);
                            g.clone()
                        };
                        (state.on_command)(UiCommand::SetSessionDisplayPrefs {
                            resolution_mode: p.resolution_mode,
                            restore_on_disconnect: p.restore_display_on_disconnect,
                            view_scale_mode: p.view_scale_mode,
                            target_fps: p.target_fps,
                            max_bitrate_mbps: p.max_bitrate_mbps,
                            show_remote_cursor: p.show_remote_cursor,
                            prefer_444: p.prefer_444,
                            prefer_hdr: p.prefer_hdr,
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
                        let snap = state
                            .snapshot
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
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
                            let snap = state
                                .snapshot
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone();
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
        state.widgets = Some(build_main_layout(hwnd));
        refresh_main(hwnd, state, true);
        refresh_main_theme(hwnd, state);
        state.tray_added = add_tray_icon(hwnd);
        return LRESULT(0);
    }

    let ptr_val = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if ptr_val == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *(ptr_val as *mut ControlWndState);

    match msg {
        WM_NN_REFRESH_UI | WM_NN_LANG_CHANGED => {
            refresh_main(hwnd, state, msg == WM_NN_LANG_CHANGED);
            if let Some(sh) = state.settings_hwnd {
                let _ = PostMessageW(Some(sh), WM_NN_REFRESH_UI, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_SIZE => {
            layout_home(hwnd, state);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            dpi_change(hwnd, lparam);
            layout_home(hwnd, state);
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let (width, height) =
                style::outer_size(hwnd, HOME_MIN, GetDpiForWindow(hwnd), WS_OVERLAPPEDWINDOW);
            (*(lparam.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT {
                x: width,
                y: height,
            };
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            if update_palette(hwnd, &mut state.palette) {
                refresh_main_theme(hwnd, state);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_DRAWITEM if matches!(wparam.0, ID_CTRL_SAVED_LIST | ID_CTRL_WIN_LIST) => {
            style::list_item(lparam, state.metrics, &state.palette, &state.fonts)
        }
        WM_DRAWITEM => style::action(lparam, state.metrics, &state.palette, state.mode, None),
        WM_CTLCOLORLISTBOX
            if matches!(
                GetDlgCtrlID(HWND(lparam.0 as *mut c_void)) as usize,
                ID_CTRL_SAVED_LIST | ID_CTRL_WIN_LIST | ID_SET_HOST_AUTH_LIST
            ) =>
        {
            SetBkColor(HDC(wparam.0 as *mut c_void), state.palette.card_color);
            LRESULT(state.palette.card_brush.0 as isize)
        }
        WM_CTLCOLORBTN => {
            let ctrl = HWND(lparam.0 as *mut c_void);
            let id = GetDlgCtrlID(ctrl) as usize;
            LRESULT(style::button_bg_brush(id, &state.palette).0 as isize)
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => state.palette.field_color(wparam),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let m = state.metrics;
            let mode = state.mode;
            let lang = state.lang;
            let icon = state.app_icon;
            let palette = &state.palette;
            let cached_qr = state.cached_qr.as_ref();
            let widgets = state.widgets.as_ref();
            let wordmark = &mut state.wordmark;
            state
                .back_buffer
                .paint(hwnd, dc, ps.rcPaint, palette.canvas_brush, |buf, dirty| {
                    style::paint_home(
                        buf, dirty, m, palette, mode, lang, icon, cached_qr, widgets, wordmark,
                    );
                });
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
        windows::Win32::UI::WindowsAndMessaging::WM_TIMER if wparam.0 == 1 => {
            let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(Some(hwnd), 1);
            if let Some(w) = &state.widgets {
                set_text(w.host_copy_btn, i18n::t(state.lang, "host.copy"));
            }
            LRESULT(0)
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
                let snap = state
                    .snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let prefs = state
                    .prefs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let id = match (id, notify as u32) {
                    (ID_CTRL_WIN_LIST, LBN_DBLCLK) => ID_CTRL_OPEN_WIN_BTN,
                    (ID_CTRL_SAVED_LIST, LBN_DBLCLK) => ID_CTRL_RECONNECT_BTN,
                    _ => id,
                };
                match id {
                    ID_CTRL_TICKET_EDIT if notify == EN_CHANGE as usize => {
                        update_ticket_actions(w, prefs.lang)
                    }
                    ID_CTRL_TICKET_EDIT
                        if notify == EN_SETFOCUS as usize || notify == EN_KILLFOCUS as usize =>
                    {
                        if state.mode.pairing() && state.metrics.width > 0 {
                            let mut rc =
                                style::ticket_box_rect(state.metrics, state.mode, state.lang);
                            rc.left -= 2;
                            rc.top -= 2;
                            rc.right += 2;
                            rc.bottom += 2;
                            let _ = InvalidateRect(Some(hwnd), Some(&rc), false);
                        }
                    }
                    ID_CTRL_SAVED_LIST | ID_CTRL_WIN_LIST if notify == LBN_SELCHANGE as usize => {
                        refresh_selection(w, snap.controller_connected)
                    }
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
                    ID_OPEN_DOWNLOADS_BTN => open_downloads(),
                    ID_TRAY_OPEN => {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                        let _ = SetForegroundWindow(hwnd);
                    }
                    ID_TRAY_COPY_TICKET => {
                        if ticket_preview(&snap).is_some() {
                            let _ = clipboard::write_clipboard_text(&snap.current_ticket);
                        }
                    }
                    ID_TRAY_QUIT => {
                        state.force_quit = true;
                        (state.on_command)(UiCommand::Shutdown);
                        let _ = DestroyWindow(hwnd);
                    }
                    ID_HOST_TOGGLE_BTN if !snap.host_starting => {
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
                        let value = is_checked(w.host_readonly_check);
                        state
                            .prefs
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .read_only = value;
                        if let Some(settings) = state.settings_hwnd {
                            if let Ok(ctrl) = GetDlgItem(Some(settings), ID_SET_READONLY as i32) {
                                check(ctrl, value);
                            }
                        }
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
                        if ticket_preview(&snap).is_some() {
                            let _ = clipboard::write_clipboard_text(&snap.current_ticket);
                            set_text(w.host_copy_btn, i18n::t(prefs.lang, "host.copied"));
                            let _ = windows::Win32::UI::WindowsAndMessaging::SetTimer(
                                Some(hwnd),
                                1,
                                1700,
                                None,
                            );
                        }
                    }
                    ID_CTRL_PASTE_BTN => {
                        if !get_edit_text(w.ctrl_ticket_edit).trim().is_empty() {
                            set_text(w.ctrl_ticket_edit, "");
                            let _ = SetFocus(Some(w.ctrl_ticket_edit));
                        } else if let Some(txt) = clipboard::read_clipboard_text() {
                            let trimmed = txt.trim();
                            if !trimmed.is_empty() {
                                set_text(w.ctrl_ticket_edit, trimmed);
                            }
                        }
                    }
                    ID_CTRL_CONNECT_BTN if state.mode.pairing() => {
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
                    ID_CTRL_RECONNECT_BTN if state.mode.pairing() => {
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
            boxed.palette.dispose();
            drop(boxed);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
