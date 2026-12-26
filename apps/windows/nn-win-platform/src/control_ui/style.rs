//! Native controls keep their keyboard and accessibility behavior. The parent draws only
//! the card surfaces, the empty illustration, status badge and push-button faces.
use super::*;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateRectRgnIndirect, DeleteDC,
    DrawFocusRect, DrawTextW, Ellipse, GetDC, GetMonitorInfoW, GetTextExtentPoint32W, LineTo,
    MapWindowPoints, MonitorFromWindow, MoveToEx, PtInRect, ReleaseDC, RoundRect, SelectClipRgn,
    SelectObject, SetDCBrushColor, ValidateRect, DC_BRUSH, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, HBITMAP, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PS_SOLID, SRCCOPY,
};
use windows::Win32::Graphics::GdiPlus as gdip;
use windows::Win32::UI::Controls::{
    SetWindowTheme, DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_HOTLIGHT, ODS_NOFOCUSRECT,
    ODS_SELECTED, WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, IsWindowEnabled, ReleaseCapture, SetCapture, VK_SPACE,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, RemoveWindowSubclass, SHCreateMemStream, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BeginDeferWindowPos, DeferWindowPos, DrawIconEx, EndDeferWindowPos, GetParent, GetWindowRect,
    IsWindowVisible, SetWindowPos, BM_CLICK, BM_SETSTYLE, CB_GETDROPPEDSTATE, CB_GETITEMHEIGHT,
    CB_SETITEMHEIGHT, CB_SHOWDROPDOWN, DI_NORMAL, DLGC_BUTTON, GWL_STYLE, HDWP, HICON, LB_GETCOUNT,
    LB_GETITEMRECT, SET_WINDOW_POS_FLAGS, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, WINDOW_STYLE, WM_CAPTURECHANGED, WM_ENABLE, WM_GETDLGCODE,
    WM_GETFONT, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY,
    WM_PRINTCLIENT, WM_SETFOCUS, WM_SETTEXT, WM_UPDATEUISTATE, WS_VISIBLE,
};

const BRAND_WORDMARK_LIGHT_PNG: &[u8] =
    include_bytes!("../../../../../assets/logo/nnremote-brand-text-light.png");
const BRAND_WORDMARK_DARK_PNG: &[u8] =
    include_bytes!("../../../../../assets/logo/nnremote-brand-text-dark.png");

const SUBCLASS_OWNER_DRAW: usize = 10;
const SUBCLASS_LISTBOX: usize = 11;
const SUBCLASS_TOGGLE: usize = 12;
const SUBCLASS_COMBO: usize = 13;

/// 缓存解码后的品牌字标 GDI+ 位图，避免每次 WM_PAINT 重复解码 PNG 造成卡顿与闪烁。
#[derive(Default)]
pub(super) struct BrandWordmarkCache {
    light: *mut gdip::GpBitmap,
    dark: *mut gdip::GpBitmap,
}

impl BrandWordmarkCache {
    unsafe fn load(bytes: &[u8]) -> *mut gdip::GpBitmap {
        let Some(stream) = SHCreateMemStream(Some(bytes)) else {
            return std::ptr::null_mut();
        };
        let mut bitmap: *mut gdip::GpBitmap = std::ptr::null_mut();
        if gdip::GdipCreateBitmapFromStream(&stream, &mut bitmap) == gdip::Ok {
            bitmap
        } else {
            std::ptr::null_mut()
        }
    }

    /// 使用 GDI+ 双三次高质量抗锯齿绘制固定品牌字标图（零系统字体依赖，跨平台视觉完全一致）。
    pub(super) unsafe fn draw(&mut self, dc: HDC, rc: RECT, dark: bool) {
        let slot = if dark {
            &mut self.dark
        } else {
            &mut self.light
        };
        if slot.is_null() {
            *slot = Self::load(if dark {
                BRAND_WORDMARK_DARK_PNG
            } else {
                BRAND_WORDMARK_LIGHT_PNG
            });
        }
        let bitmap = *slot;
        if bitmap.is_null() {
            return;
        }
        let mut graphics: *mut gdip::GpGraphics = std::ptr::null_mut();
        if gdip::GdipCreateFromHDC(dc, &mut graphics) == gdip::Ok && !graphics.is_null() {
            let _ =
                gdip::GdipSetInterpolationMode(graphics, gdip::InterpolationModeHighQualityBicubic);
            let _ = gdip::GdipSetSmoothingMode(graphics, gdip::SmoothingModeAntiAlias);
            let _ = gdip::GdipDrawImageRectI(
                graphics,
                bitmap.cast(),
                rc.left,
                rc.top,
                (rc.right - rc.left).max(1),
                (rc.bottom - rc.top).max(1),
            );
            let _ = gdip::GdipDeleteGraphics(graphics);
        }
    }
}

impl Drop for BrandWordmarkCache {
    fn drop(&mut self) {
        unsafe {
            for bmp in [self.light, self.dark] {
                if !bmp.is_null() {
                    let _ = gdip::GdipDisposeImage(bmp.cast());
                }
            }
        }
    }
}

/// 顶层窗口离屏双缓冲，保证每帧先在内存 DC 完整合成后再单次 BitBlt 上屏。
#[derive(Default)]
pub(super) struct BackBuffer {
    dc: HDC,
    bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    w: i32,
    h: i32,
}

impl BackBuffer {
    unsafe fn reset(&mut self) {
        if !self.dc.is_invalid() {
            if !self.old_bmp.is_invalid() {
                let _ = SelectObject(self.dc, self.old_bmp);
                self.old_bmp = HGDIOBJ::default();
            }
            if !self.bmp.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.bmp.0));
                self.bmp = HBITMAP::default();
            }
            let _ = DeleteDC(self.dc);
            self.dc = HDC::default();
        }
        self.w = 0;
        self.h = 0;
    }

    unsafe fn ensure(&mut self, target_dc: HDC, w: i32, h: i32) -> Option<HDC> {
        if w <= 0 || h <= 0 {
            return None;
        }
        if !self.dc.is_invalid() && !self.bmp.is_invalid() && self.w == w && self.h == h {
            return Some(self.dc);
        }
        self.reset();
        let dc = CreateCompatibleDC(Some(target_dc));
        if dc.is_invalid() {
            return None;
        }
        let bmp = CreateCompatibleBitmap(target_dc, w, h);
        if bmp.is_invalid() {
            let _ = DeleteDC(dc);
            return None;
        }
        let old_bmp = SelectObject(dc, HGDIOBJ(bmp.0));
        self.dc = dc;
        self.bmp = bmp;
        self.old_bmp = old_bmp;
        self.w = w;
        self.h = h;
        Some(dc)
    }

    pub(super) unsafe fn paint(
        &mut self,
        hwnd: HWND,
        target_dc: HDC,
        dirty: RECT,
        bg: HBRUSH,
        draw: impl FnOnce(HDC, RECT),
    ) {
        let mut client = RECT::default();
        if GetClientRect(hwnd, &mut client).is_err() || client.right <= 0 || client.bottom <= 0 {
            return;
        }
        let clip = RECT {
            left: dirty.left.max(0),
            top: dirty.top.max(0),
            right: dirty.right.min(client.right),
            bottom: dirty.bottom.min(client.bottom),
        };
        if clip.right <= clip.left || clip.bottom <= clip.top {
            return;
        }
        if let Some(mem_dc) = self.ensure(target_dc, client.right, client.bottom) {
            let rgn = CreateRectRgnIndirect(&clip);
            let _ = SelectClipRgn(mem_dc, Some(rgn));
            let _ = DeleteObject(HGDIOBJ(rgn.0));
            FillRect(mem_dc, &clip, bg);
            draw(mem_dc, clip);
            let _ = SelectClipRgn(mem_dc, None);
            let _ = BitBlt(
                target_dc,
                clip.left,
                clip.top,
                clip.right - clip.left,
                clip.bottom - clip.top,
                Some(mem_dc),
                clip.left,
                clip.top,
                SRCCOPY,
            );
        } else {
            FillRect(target_dc, &clip, bg);
            draw(target_dc, clip);
        }
    }
}

impl Drop for BackBuffer {
    fn drop(&mut self) {
        unsafe {
            self.reset();
        }
    }
}

/// 控件级离屏双缓冲：始终以 (0, 0, w, h) 为本地坐标绘制，避免 SetViewportOrgEx 与 GDI+ 坐标偏差。
unsafe fn paint_buffered_local(target_dc: HDC, target_rc: RECT, draw: impl FnOnce(HDC, RECT)) {
    let w = target_rc.right - target_rc.left;
    let h = target_rc.bottom - target_rc.top;
    if w <= 0 || h <= 0 {
        return;
    }
    let mem_dc = CreateCompatibleDC(Some(target_dc));
    if mem_dc.is_invalid() {
        draw(target_dc, target_rc);
        return;
    }
    let bmp = CreateCompatibleBitmap(target_dc, w, h);
    if bmp.is_invalid() {
        let _ = DeleteDC(mem_dc);
        draw(target_dc, target_rc);
        return;
    }
    let old_bmp = SelectObject(mem_dc, HGDIOBJ(bmp.0));
    let local_rc = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    draw(mem_dc, local_rc);
    let _ = BitBlt(
        target_dc,
        target_rc.left,
        target_rc.top,
        w,
        h,
        Some(mem_dc),
        0,
        0,
        SRCCOPY,
    );
    let _ = SelectObject(mem_dc, old_bmp);
    let _ = DeleteObject(HGDIOBJ(bmp.0));
    let _ = DeleteDC(mem_dc);
}

unsafe fn fill_solid(dc: HDC, rc: RECT, color: COLORREF) {
    let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
    let _ = SetDCBrushColor(dc, color);
    FillRect(dc, &rc, brush);
}

fn rects_intersect(a: RECT, b: RECT) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

fn palette_card_color(dark: bool) -> COLORREF {
    if dark {
        rgb(44, 44, 46)
    } else {
        rgb(250, 250, 251)
    }
}

fn palette_text_primary(dark: bool) -> COLORREF {
    if dark {
        rgb(244, 244, 246)
    } else {
        rgb(30, 30, 33)
    }
}

fn palette_text_muted(dark: bool) -> COLORREF {
    if dark {
        rgb(180, 180, 188)
    } else {
        rgb(103, 103, 111)
    }
}

fn palette_accent(dark: bool) -> COLORREF {
    if dark {
        rgb(105, 177, 255)
    } else {
        rgb(21, 97, 222)
    }
}

fn palette_muted_fill(dark: bool) -> COLORREF {
    if dark {
        rgb(66, 66, 70)
    } else {
        rgb(238, 238, 241)
    }
}

pub(super) fn is_combo_id(id: usize) -> bool {
    matches!(
        id,
        ID_SET_LANG_COMBO
            | ID_SET_RES_MODE_COMBO
            | ID_SET_VIEW_MODE_COMBO
            | ID_SET_FPS_COMBO
            | ID_SET_BITRATE_COMBO
            | ID_SET_POLICY_COMBO
            | ID_SET_HUD_MODE_COMBO
            | ID_CTRL_RES_COMBO
            | ID_CTRL_SCALE_COMBO
    )
}

pub(super) fn is_toggle_id(id: usize) -> bool {
    matches!(
        id,
        ID_HOST_READONLY_CHECK
            | ID_SET_CLIPBOARD_CHECK
            | ID_SET_AUDIO_CHECK
            | ID_SET_AUTO_RECONNECT_CHECK
            | ID_SET_AUTOLOGIN_CHECK
            | ID_SET_RESTORE_DISP_CHECK
            | ID_SET_AUTO_UPDATE_CHECK
            | ID_SET_CURSOR
            | ID_SET_READONLY
    )
}

pub(super) fn button_bg_brush(id: usize, pal: &FluentPalette) -> HBRUSH {
    let nav = (ID_PAGE_FIRST..=ID_PAGE_LAST).contains(&id);
    let toolbar = matches!(
        id,
        ID_OPEN_SETTINGS_BTN | ID_OPEN_DOWNLOADS_BTN | ID_UPDATE_ACTION_BTN
    );
    if nav || toolbar {
        pal.canvas_brush
    } else if id == ID_CTRL_PASTE_BTN {
        pal.field_brush
    } else {
        pal.card_brush
    }
}

pub(super) fn ticket_box_rect(m: Metrics, mode: HomeMode, lang: WinLang) -> RECT {
    let c = Cards::new(m, mode);
    let x = c.right + 20;
    let w = c.width - 40 - connect_width(lang) - 8;
    m.rc((x, c.top + 70, w, 38))
}

pub(super) fn qr_box_rect(m: Metrics, mode: HomeMode) -> RECT {
    let c = Cards::new(m, mode);
    let center = c.left + c.width / 2;
    m.rc((center - c.qr_size / 2, c.qr_top, c.qr_size, c.qr_size))
}

/// 批量提交子控件位置与显隐变化，减少逐个 SetWindowPos 带来的连环重绘。
pub(super) struct LayoutBatch {
    hdwp: Option<HDWP>,
    parent: HWND,
}

impl LayoutBatch {
    pub(super) unsafe fn new(parent: HWND, count: i32) -> Self {
        Self {
            hdwp: BeginDeferWindowPos(count).ok(),
            parent,
        }
    }

    unsafe fn move_window(
        &mut self,
        hwnd: HWND,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: SET_WINDOW_POS_FLAGS,
    ) {
        if let Some(hdwp) = self.hdwp.take() {
            if let Ok(next) = DeferWindowPos(hdwp, hwnd, None, x, y, cx, cy, flags) {
                self.hdwp = Some(next);
                return;
            }
        }
        let _ = SetWindowPos(hwnd, None, x, y, cx, cy, flags);
    }

    pub(super) unsafe fn finish(mut self) {
        if let Some(hdwp) = self.hdwp.take() {
            let _ = EndDeferWindowPos(hdwp);
        }
    }
}

impl Drop for LayoutBatch {
    fn drop(&mut self) {
        if let Some(hdwp) = self.hdwp.take() {
            unsafe {
                let _ = EndDeferWindowPos(hdwp);
            }
        }
    }
}

type Slot = (i32, i32, i32, i32);

pub(super) unsafe fn app_icon() -> HICON {
    let inst = GetModuleHandleW(None).unwrap_or_default();
    LoadIconW(Some(inst.into()), PCWSTR(std::ptr::without_provenance(1))).unwrap_or_default()
}

pub(super) unsafe fn outer_size(
    hwnd: HWND,
    size: (i32, i32),
    dpi: u32,
    style: WINDOW_STYLE,
) -> (i32, i32) {
    let mut rc = RECT {
        right: (size.0 * dpi as i32 + 48) / 96,
        bottom: (size.1 * dpi as i32 + 48) / 96,
        ..Default::default()
    };
    let _ = AdjustWindowRectExForDpi(&mut rc, style, false, Default::default(), dpi);
    let mut w = rc.right - rc.left;
    let mut h = rc.bottom - rc.top;
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info).as_bool() {
        let work = info.rcWork;
        w = w.min(work.right - work.left);
        h = h.min(work.bottom - work.top);
    }
    (w, h)
}

pub(super) unsafe fn metrics(hwnd: HWND, min: (i32, i32)) -> Option<Metrics> {
    let mut rc = RECT::default();
    GetClientRect(hwnd, &mut rc).ok()?;
    if rc.right == 0 || rc.bottom == 0 {
        return None;
    }
    Some(Metrics::fit(
        rc.right,
        rc.bottom,
        GetDpiForWindow(hwnd) as i32,
        min,
    ))
}

unsafe fn has_visible_style(hwnd: HWND) -> bool {
    (GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_VISIBLE.0) != 0
}

impl Metrics {
    pub(super) fn rc(self, (x, y, w, h): Slot) -> RECT {
        RECT {
            left: self.px(x),
            top: self.px(y),
            right: self.px(x + w),
            bottom: self.px(y + h),
        }
    }

    pub(super) unsafe fn place(
        self,
        batch: &mut LayoutBatch,
        hwnd: HWND,
        show: bool,
        slot: Slot,
        font: HFONT,
    ) {
        let was_visible = has_visible_style(hwnd);
        let flags = SWP_NOACTIVATE | SWP_NOZORDER;
        if !show {
            if was_visible {
                batch.move_window(
                    hwnd,
                    0,
                    0,
                    0,
                    0,
                    flags | SWP_NOMOVE | SWP_NOSIZE | SWP_HIDEWINDOW,
                );
            }
            return;
        }
        let rc = self.rc(slot);
        let id = GetDlgCtrlID(hwnd) as usize;
        let combo = is_combo_id(id);
        let mut combo_height_changed = false;
        if slot.3 >= 150 && combo {
            let target_h = self.px(24);
            let cur_h =
                SendMessageW(hwnd, CB_GETITEMHEIGHT, Some(WPARAM(usize::MAX)), None).0 as i32;
            if cur_h != target_h {
                let _ = SendMessageW(
                    hwnd,
                    CB_SETITEMHEIGHT,
                    Some(WPARAM(usize::MAX)),
                    Some(LPARAM(target_h as isize)),
                );
                combo_height_changed = true;
            }
        }
        let font_changed = SendMessageW(hwnd, WM_GETFONT, None, None).0 != font.0 as isize;
        if font_changed {
            let _ = SendMessageW(
                hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(0)),
            );
        }
        let mut cur_rc = RECT::default();
        let same_rect = was_visible && GetWindowRect(hwnd, &mut cur_rc).is_ok() && {
            let mut pts = [
                POINT {
                    x: cur_rc.left,
                    y: cur_rc.top,
                },
                POINT {
                    x: cur_rc.right,
                    y: cur_rc.bottom,
                },
            ];
            let _ = MapWindowPoints(None, Some(batch.parent), &mut pts);
            let same_pos = pts[0].x == rc.left && pts[0].y == rc.top;
            let same_w = (pts[1].x - pts[0].x) == (rc.right - rc.left);
            let same_h = combo || (pts[1].y - pts[0].y) == (rc.bottom - rc.top);
            same_pos && same_w && same_h
        };
        if !same_rect || combo_height_changed {
            batch.move_window(
                hwnd,
                rc.left,
                rc.top,
                rc.right - rc.left,
                rc.bottom - rc.top,
                flags
                    | if was_visible {
                        SET_WINDOW_POS_FLAGS(0)
                    } else {
                        SWP_SHOWWINDOW
                    },
            );
        } else if font_changed {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

pub(super) struct Fonts {
    dpi: i32,
    lang: WinLang,
    pub body: HFONT,
    pub title: HFONT,
    pub small: HFONT,
    pub label: HFONT,
}

impl Fonts {
    pub(super) unsafe fn new(dpi: i32, lang: WinLang) -> Self {
        let face = if lang == WinLang::ZhCn {
            "Microsoft YaHei UI"
        } else {
            "Segoe UI"
        };
        let font = |px, weight| {
            let height: i32 = (px * dpi + 48) / 96;
            create_ui_font(-height, weight, face)
        };
        Self {
            dpi,
            lang,
            body: font(14, 400),
            title: font(16, 600),
            small: font(13, 400),
            label: font(14, 600),
        }
    }
    pub(super) unsafe fn refresh(&mut self, m: Metrics, lang: WinLang) {
        if self.dpi != m.dpi || self.lang != lang {
            *self = Self::new(m.dpi, lang);
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.body, self.title, self.small, self.label] {
            if !f.is_invalid() {
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
        }
    }
}

impl FluentPalette {
    pub(super) fn accent(&self) -> COLORREF {
        if self.dark {
            rgb(105, 177, 255)
        } else {
            rgb(21, 97, 222)
        }
    }
    pub(super) fn muted_fill(&self) -> COLORREF {
        if self.dark {
            rgb(66, 66, 70)
        } else {
            rgb(238, 238, 241)
        }
    }
    fn hairline(&self) -> COLORREF {
        if self.dark {
            rgb(67, 67, 71)
        } else {
            rgb(231, 231, 234)
        }
    }
    pub(super) fn field(&self) -> COLORREF {
        if self.dark {
            rgb(37, 37, 40)
        } else {
            rgb(255, 255, 255)
        }
    }
    pub(super) unsafe fn field_color(&self, wp: WPARAM) -> LRESULT {
        let dc = HDC(wp.0 as *mut c_void);
        SetBkColor(dc, self.field());
        SetTextColor(dc, self.text_primary);
        LRESULT(self.field_brush.0 as isize)
    }
    pub(super) unsafe fn theme(&self, controls: &[HWND]) {
        let theme = if self.dark {
            windows_core::w!("DarkMode_Explorer")
        } else {
            windows_core::w!("Explorer")
        };
        for &ctrl in controls {
            let id = GetDlgCtrlID(ctrl) as usize;
            if is_toggle_id(id) {
                install_toggle_subclass(ctrl, self.dark);
                continue;
            }
            let _ = SetWindowTheme(ctrl, theme, PCWSTR::null());
            if matches!(
                id,
                ID_CTRL_SAVED_LIST | ID_CTRL_WIN_LIST | ID_SET_HOST_AUTH_LIST
            ) {
                install_listbox_subclass(ctrl, self.dark);
                continue;
            }
            if is_combo_id(id) {
                install_combo_subclass(ctrl, self.dark);
            }
        }
    }
}

pub(super) struct DrawingSession(usize);

impl DrawingSession {
    pub(super) unsafe fn start() -> Self {
        let mut token = 0;
        let input = gdip::GdiplusStartupInput {
            GdiplusVersion: 1,
            SuppressExternalCodecs: true.into(),
            ..Default::default()
        };
        let _ = gdip::GdiplusStartup(&mut token, &input, std::ptr::null_mut());
        Self(token)
    }
}

impl Drop for DrawingSession {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                gdip::GdiplusShutdown(self.0);
            }
        }
    }
}

// GDI+ is only used for smooth curves. QR modules stay pixel-aligned in GDI.
unsafe fn smooth_rect(dc: HDC, rc: RECT, radius: i32, fill: COLORREF, border: COLORREF) -> bool {
    let mut graphics = std::ptr::null_mut();
    if gdip::GdipCreateFromHDC(dc, &mut graphics) != gdip::Ok {
        return false;
    }
    let _ = gdip::GdipSetSmoothingMode(graphics, gdip::SmoothingModeAntiAlias);
    let _ = gdip::GdipSetPixelOffsetMode(graphics, gdip::PixelOffsetModeHalf);
    let layer = |color: COLORREF, inset: i32| {
        let d = ((radius - inset) * 2)
            .min(rc.bottom - rc.top - 2 * inset)
            .min(rc.right - rc.left - 2 * inset);
        if d <= 0 {
            return false;
        }
        let mut path = std::ptr::null_mut();
        if gdip::GdipCreatePath(gdip::FillModeAlternate, &mut path) != gdip::Ok {
            return false;
        }
        let x = rc.left + inset;
        let y = rc.top + inset;
        let r = rc.right - inset - d;
        let b = rc.bottom - inset - d;
        for (left, top, start) in [(x, y, 180.), (r, y, 270.), (r, b, 0.), (x, b, 90.)] {
            let _ = gdip::GdipAddPathArcI(path, left, top, d, d, start, 90.);
        }
        let _ = gdip::GdipClosePathFigure(path);
        let argb = 0xff000000 | ((color.0 & 255) << 16) | (color.0 & 0xff00) | (color.0 >> 16);
        let mut brush = std::ptr::null_mut();
        let mut ok = false;
        if gdip::GdipCreateSolidFill(argb, &mut brush) == gdip::Ok {
            ok = gdip::GdipFillPath(graphics, brush.cast(), path) == gdip::Ok;
            let _ = gdip::GdipDeleteBrush(brush.cast());
        }
        let _ = gdip::GdipDeletePath(path);
        ok
    };
    let ok = layer(border, 0) && (fill == border || layer(fill, 1));
    let _ = gdip::GdipDeleteGraphics(graphics);
    ok
}

unsafe fn rounded(dc: HDC, rc: RECT, radius: i32, fill: COLORREF, border: COLORREF) {
    if smooth_rect(dc, rc, radius, fill, border) {
        return;
    }
    let brush = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, 1, border);
    let old_b = SelectObject(dc, HGDIOBJ(brush.0));
    let old_p = SelectObject(dc, HGDIOBJ(pen.0));
    let _ = RoundRect(
        dc,
        rc.left,
        rc.top,
        rc.right,
        rc.bottom,
        radius * 2,
        radius * 2,
    );
    let _ = SelectObject(dc, old_b);
    let _ = SelectObject(dc, old_p);
    let _ = DeleteObject(HGDIOBJ(brush.0));
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

unsafe fn stroke(dc: HDC, width: i32, color: COLORREF, draw: impl FnOnce()) {
    let pen = CreatePen(PS_SOLID, width.max(1), color);
    let old = SelectObject(dc, HGDIOBJ(pen.0));
    draw();
    let _ = SelectObject(dc, old);
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

unsafe fn line(dc: HDC, x: i32, y: i32, right: i32, bottom: i32) {
    let _ = MoveToEx(dc, x, y, None);
    let _ = LineTo(dc, right, bottom);
}

unsafe fn computer(dc: HDC, rc: RECT, laptop: bool, color: COLORREF, fill: COLORREF) {
    let width = rc.right - rc.left;
    let unit = (width / 14).max(1);
    let x = rc.left + unit;
    let y = rc.top + unit;
    let right = rc.right - unit;
    let bottom = rc.bottom - if laptop { unit * 2 } else { 3 * unit };
    let brush = CreateSolidBrush(fill);
    let old = SelectObject(dc, HGDIOBJ(brush.0));
    stroke(dc, unit, color, || {
        let _ = RoundRect(dc, x, y, right, bottom, 4 * unit, 4 * unit);
        let middle = (rc.left + rc.right) / 2;
        if laptop {
            line(dc, rc.left, bottom + unit, rc.right, bottom + unit);
            line(dc, middle - unit, y + unit, middle + unit, y + unit);
        } else {
            line(dc, middle, bottom, middle, rc.bottom - unit);
            line(
                dc,
                middle - 3 * unit,
                rc.bottom - unit,
                middle + 3 * unit + 1,
                rc.bottom - unit,
            );
        }
    });
    let _ = SelectObject(dc, old);
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

unsafe fn gear(dc: HDC, cx: i32, cy: i32, size: i32, color: COLORREF, fill: COLORREF) {
    let brush = CreateSolidBrush(fill);
    let old = SelectObject(dc, HGDIOBJ(brush.0));
    let r = (size * 3 / 8).max(4);
    stroke(dc, (size / 9).max(1), color, || {
        for i in 0..8 {
            let a = std::f32::consts::FRAC_PI_4 * i as f32;
            let x = |d: i32| cx + (a.cos() * d as f32).round() as i32;
            let y = |d: i32| cy + (a.sin() * d as f32).round() as i32;
            line(dc, x(r - 1), y(r - 1), x(size / 2 + 1), y(size / 2 + 1));
        }
    });
    stroke(dc, size / 14, color, || {
        for radius in [r, (r / 2).max(2)] {
            let _ = Ellipse(
                dc,
                cx - radius,
                cy - radius,
                cx + radius + 1,
                cy + radius + 1,
            );
        }
    });
    let _ = SelectObject(dc, old);
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

pub(super) unsafe fn action(
    lp: LPARAM,
    m: Metrics,
    pal: &FluentPalette,
    mode: HomeMode,
    selected: Option<usize>,
) -> LRESULT {
    let item = &*(lp.0 as *const DRAWITEMSTRUCT);
    let id = item.CtlID as usize;
    if is_toggle_id(id) {
        paint_buffered_local(item.hDC, item.rcItem, |dc, rc| {
            draw_toggle_face(item.hwndItem, dc, rc, pal.dark);
        });
        return LRESULT(1);
    }
    let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
    let hot = item.itemState.0 & ODS_HOTLIGHT.0 != 0;
    let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
    let primary = (id == ID_HOST_REISSUE_BTN && mode.expired)
        || matches!(
            id,
            ID_CTRL_CONNECT_BTN
                | ID_CTRL_RECONNECT_BTN
                | ID_CTRL_OPEN_DISPLAY_BTN
                | ID_HOST_COPY_TICKET_BTN
                | ID_SET_CHECK_UPDATE_BTN
        )
        || (id == ID_HOST_TOGGLE_BTN && !mode.sharing);
    let destructive = matches!(
        id,
        ID_HOST_KICK_PEER_BTN | ID_CTRL_DISCONNECT_BTN | ID_SET_HOST_REVOKE_BTN
    ) || (id == ID_HOST_TOGGLE_BTN && mode.sharing);
    let nav = (ID_PAGE_FIRST..=ID_PAGE_LAST).contains(&id);
    let toolbar = matches!(
        id,
        ID_OPEN_SETTINGS_BTN | ID_OPEN_DOWNLOADS_BTN | ID_UPDATE_ACTION_BTN
    );
    let background = button_bg_brush(id, pal);
    let white = rgb(255, 255, 255);
    let (fill, ink) = if id == ID_HOST_STATE && mode.sharing {
        (
            if pal.dark {
                rgb(29, 68, 53)
            } else {
                rgb(222, 245, 232)
            },
            if pal.dark {
                rgb(103, 221, 156)
            } else {
                rgb(24, 122, 67)
            },
        )
    } else if id == ID_HOST_STATE {
        (pal.muted_fill(), pal.text_muted)
    } else if disabled {
        (
            pal.muted_fill(),
            if pal.dark {
                rgb(172, 172, 178)
            } else {
                rgb(136, 136, 143)
            },
        )
    } else if primary || selected == Some(id) {
        (
            if pressed {
                rgb(21, 84, 200)
            } else if hot {
                rgb(38, 100, 232)
            } else {
                rgb(50, 116, 248)
            },
            white,
        )
    } else if destructive {
        (
            if pal.dark {
                rgb(80, 47, 48)
            } else {
                rgb(255, 235, 235)
            },
            if pal.dark {
                rgb(255, 142, 133)
            } else {
                rgb(194, 47, 48)
            },
        )
    } else if nav && !pressed && !hot {
        (pal.canvas_color, pal.text_primary)
    } else if toolbar && !pressed && !hot {
        (
            pal.canvas_color,
            if id == ID_UPDATE_ACTION_BTN {
                pal.accent()
            } else {
                pal.text_muted
            },
        )
    } else if pressed || hot {
        (
            if pal.dark {
                rgb(72, 74, 83)
            } else {
                rgb(221, 229, 245)
            },
            pal.accent(),
        )
    } else {
        (
            pal.muted_fill(),
            if id == ID_CTRL_PASTE_BTN {
                pal.text_muted
            } else {
                pal.text_primary
            },
        )
    };
    let edge = if toolbar && !pressed && !hot {
        if pal.dark {
            rgb(71, 71, 73)
        } else {
            rgb(210, 210, 215)
        }
    } else {
        fill
    };
    let round = if destructive || id == ID_HOST_STATE {
        14
    } else if toolbar || id == ID_CTRL_PASTE_BTN {
        7
    } else {
        10
    };
    let focus_ring =
        (item.itemState.0 & ODS_FOCUS.0 != 0) && (item.itemState.0 & ODS_NOFOCUSRECT.0 == 0);
    paint_buffered_local(item.hDC, item.rcItem, |dc, full_rc| {
        FillRect(dc, &full_rc, background);
        rounded(dc, full_rc, m.px(round), fill, edge);
        let mut rc = full_rc;
        let mut text: Vec<u16> = get_edit_text(item.hwndItem).encode_utf16().collect();
        let font = SendMessageW(item.hwndItem, WM_GETFONT, None, None);
        let old = SelectObject(dc, HGDIOBJ(font.0 as *mut c_void));
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, ink);
        if id == ID_OPEN_SETTINGS_BTN {
            let mut sz = SIZE::default();
            let _ = GetTextExtentPoint32W(dc, &text, &mut sz);
            let space = m.px(23);
            let x = (rc.right - sz.cx - space) / 2 + m.px(8);
            gear(dc, x.max(m.px(11)), rc.bottom / 2, m.px(16), ink, fill);
            rc.left += space;
        }
        if pressed {
            rc.top += m.px(2);
        }
        let _ = DrawTextW(
            dc,
            &mut text,
            &mut rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        let _ = SelectObject(dc, old);
        if focus_ring {
            let inset = m.px(4);
            let _ = DrawFocusRect(
                dc,
                &RECT {
                    left: inset,
                    top: inset,
                    right: full_rc.right - inset,
                    bottom: full_rc.bottom - inset,
                },
            );
        }
    });
    LRESULT(1)
}

pub(super) unsafe fn card(dc: HDC, m: Metrics, slot: Slot, p: &FluentPalette) {
    let (x, y, w, h) = slot;
    let shadow = if p.dark {
        rgb(28, 28, 31)
    } else {
        rgb(223, 223, 228)
    };
    rounded(dc, m.rc((x, y + 2, w, h)), m.px(17), shadow, shadow);
    rounded(dc, m.rc(slot), m.px(17), p.card_color, p.card_color);
}

unsafe fn qr_code(dc: HDC, rc: RECT, qr: &QrMatrix, m: Metrics) {
    let size = (rc.right - rc.left).min(rc.bottom - rc.top);
    let modules = qr.size as i32;
    let cell = size / (modules + 8);
    if cell == 0 {
        return;
    }
    let white = rgb(255, 255, 255);
    rounded(dc, rc, m.px(14), white, rgb(233, 233, 237));
    let ink = HBRUSH(GetStockObject(BLACK_BRUSH).0);
    let left = rc.left + (size - cell * modules) / 2;
    let top = rc.top + (size - cell * modules) / 2;
    for row in 0..modules {
        for col in 0..modules {
            if qr.is_dark(col as usize, row as usize) {
                let x = left + col * cell;
                let y = top + row * cell;
                FillRect(
                    dc,
                    &RECT {
                        left: x,
                        top: y,
                        right: x + cell,
                        bottom: y + cell,
                    },
                    ink,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn paint_home(
    dc: HDC,
    dirty: RECT,
    m: Metrics,
    p: &FluentPalette,
    mode: HomeMode,
    lang: WinLang,
    icon: HICON,
    cached_qr: Option<&QrMatrix>,
    widgets: Option<&ControlWidgets>,
    wordmark: &mut BrandWordmarkCache,
) {
    let c = Cards::new(m, mode);
    let top_bar_rc = RECT {
        left: 0,
        top: 0,
        right: m.px(m.width),
        bottom: m.px(56),
    };
    if rects_intersect(dirty, top_bar_rc) {
        let _ = DrawIconEx(
            dc,
            m.px(c.left),
            m.px(17),
            icon,
            m.px(22),
            m.px(22),
            0,
            None,
            DI_NORMAL,
        );
        wordmark.draw(dc, m.rc((c.left + 30, 19, 99, 18)), p.dark);
        stroke(
            dc,
            1,
            if p.dark {
                rgb(50, 50, 54)
            } else {
                rgb(223, 223, 227)
            },
            || {
                line(dc, 0, m.px(54), m.px(m.width), m.px(54));
            },
        );
    }
    for x in [c.left, c.right] {
        let card_bounds = m.rc((x, c.top, c.width, c.bottom - c.top + 3));
        if !rects_intersect(dirty, card_bounds) {
            continue;
        }
        card(dc, m, (x, c.top, c.width, c.bottom - c.top), p);
        let header_rc = m.rc((x, c.top, c.width, 57));
        if rects_intersect(dirty, header_rc) {
            stroke(dc, 1, p.hairline(), || {
                line(
                    dc,
                    m.px(x + 20),
                    m.px(c.top + 55),
                    m.px(x + c.width - 20),
                    m.px(c.top + 55),
                );
            });
            computer(
                dc,
                m.rc((x + 21, c.top + 20, 18, 16)),
                x == c.right,
                p.text_muted,
                p.muted_fill(),
            );
        }
    }
    let left_bounds = m.rc((c.left, c.top, c.width, c.bottom - c.top));
    if rects_intersect(dirty, left_bounds) {
        let center = c.left + c.width / 2;
        if mode.sharing && !mode.expired {
            if let Some(qr) = cached_qr {
                let qr_rc = qr_box_rect(m, mode);
                if rects_intersect(dirty, qr_rc) {
                    qr_code(dc, qr_rc, qr, m);
                }
            }
        } else {
            let hero_rc = m.rc((center - 33, c.hero, 66, 66));
            if rects_intersect(dirty, hero_rc) {
                let shadow = if p.dark {
                    rgb(35, 35, 38)
                } else {
                    rgb(236, 236, 239)
                };
                let tile = if p.dark {
                    rgb(61, 61, 65)
                } else {
                    rgb(255, 255, 255)
                };
                rounded(
                    dc,
                    m.rc((center - 33, c.hero + 1, 66, 65)),
                    m.px(18),
                    shadow,
                    shadow,
                );
                rounded(
                    dc,
                    m.rc((center - 32, c.hero, 64, 64)),
                    m.px(18),
                    tile,
                    p.hairline(),
                );
                computer(
                    dc,
                    m.rc((center - 17, c.hero + 19, 34, 27)),
                    true,
                    p.text_muted,
                    p.muted_fill(),
                );
            }
        }
    }
    if mode.pairing() {
        let box_rc = ticket_box_rect(m, mode, lang);
        if rects_intersect(dirty, box_rc) {
            let focus = widgets.is_some_and(|ui| GetFocus() == ui.ctrl_ticket_edit);
            let border = if focus {
                p.accent()
            } else if p.dark {
                rgb(79, 79, 84)
            } else {
                rgb(222, 222, 227)
            };
            rounded(dc, box_rc, m.px(10), p.field(), border);
        }
    }
}

pub(super) unsafe fn list_item(
    lp: LPARAM,
    m: Metrics,
    p: &FluentPalette,
    fonts: &Fonts,
) -> LRESULT {
    let item = &*(lp.0 as *const DRAWITEMSTRUCT);
    let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
    let saved = item.CtlID as usize == ID_CTRL_SAVED_LIST;
    let focus_ring =
        item.itemState.0 & ODS_FOCUS.0 != 0 && item.itemState.0 & ODS_NOFOCUSRECT.0 == 0;
    paint_buffered_local(item.hDC, item.rcItem, |dc, full_rc| {
        FillRect(dc, &full_rc, p.card_brush);
        if item.itemID == u32::MAX {
            return;
        }
        let mut rc = full_rc;
        let fill = match (selected, p.dark) {
            (true, true) => rgb(38, 64, 100),
            (true, false) => rgb(220, 234, 255),
            (false, true) => rgb(53, 53, 56),
            (false, false) => rgb(242, 242, 245),
        };
        rc.bottom -= m.px(4);
        rounded(dc, rc, m.px(10), fill, fill);
        let row = row_at(item.hwndItem, item.itemID as usize);
        let (title, detail) = row.rsplit_once("  ·  ").unwrap_or((&row, ""));
        let center = (rc.top + rc.bottom) / 2;
        let mut bounds = rc;
        bounds.left += m.px(13);
        bounds.right -= m.px(12);
        let accent = if selected { p.accent() } else { p.text_muted };
        if saved {
            computer(
                dc,
                RECT {
                    left: bounds.left,
                    top: center - m.px(9),
                    right: bounds.left + m.px(21),
                    bottom: center + m.px(9),
                },
                false,
                accent,
                fill,
            );
            bounds.left += m.px(34);
        }
        SetBkMode(dc, TRANSPARENT);
        let draw = |text: &str, font: HFONT, color: COLORREF, mut area: RECT, align| {
            let old = SelectObject(dc, HGDIOBJ(font.0));
            SetTextColor(dc, color);
            let _ = DrawTextW(
                dc,
                &mut text.encode_utf16().collect::<Vec<_>>(),
                &mut area,
                align | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            let _ = SelectObject(dc, old);
        };
        let mut primary = bounds;
        let mut secondary = bounds;
        if saved {
            primary.top += m.px(4);
            primary.bottom = center;
            secondary.top = center;
            secondary.bottom -= m.px(3);
        } else {
            primary.right -= m.px(144);
            secondary.left = primary.right + m.px(6);
        }
        draw(
            title,
            if saved { fonts.label } else { fonts.body },
            p.text_primary,
            primary,
            DT_LEFT,
        );
        draw(
            detail,
            fonts.small,
            accent,
            secondary,
            if saved { DT_LEFT } else { DT_RIGHT },
        );
        if focus_ring {
            let _ = DrawFocusRect(dc, &rc);
        }
    });
    LRESULT(1)
}

pub(super) unsafe fn install_owner_draw_subclass(ctrl: HWND) {
    let _ = SetWindowSubclass(ctrl, Some(owner_draw_no_erase), SUBCLASS_OWNER_DRAW, 0);
}

pub(super) unsafe fn install_listbox_subclass(ctrl: HWND, dark: bool) {
    let _ = SetWindowSubclass(ctrl, Some(listbox_face), SUBCLASS_LISTBOX, dark as usize);
}

pub(super) unsafe fn install_toggle_subclass(ctrl: HWND, dark: bool) {
    let _ = SetWindowSubclass(ctrl, Some(toggle_face), SUBCLASS_TOGGLE, dark as usize);
}

pub(super) unsafe fn install_combo_subclass(ctrl: HWND, dark: bool) {
    let _ = SetWindowSubclass(ctrl, Some(combo_face), SUBCLASS_COMBO, dark as usize);
}

unsafe extern "system" fn owner_draw_no_erase(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        let _ = RemoveWindowSubclass(hwnd, Some(owner_draw_no_erase), id);
        return DefSubclassProc(hwnd, msg, wp, lp);
    }
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

unsafe extern "system" fn listbox_face(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    dark: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        let _ = RemoveWindowSubclass(hwnd, Some(listbox_face), id);
        return DefSubclassProc(hwnd, msg, wp, lp);
    }
    if msg == WM_ERASEBKGND {
        let dc = HDC(wp.0 as *mut c_void);
        let mut rc = RECT::default();
        if GetClientRect(hwnd, &mut rc).is_ok() {
            let count = SendMessageW(hwnd, LB_GETCOUNT, None, None).0;
            let empty_top = if count <= 0 {
                0
            } else {
                let mut last_rc = RECT::default();
                let res = SendMessageW(
                    hwnd,
                    LB_GETITEMRECT,
                    Some(WPARAM((count - 1) as usize)),
                    Some(LPARAM(&mut last_rc as *mut RECT as isize)),
                );
                if res.0 >= 0 {
                    last_rc.bottom.max(0)
                } else {
                    0
                }
            };
            if empty_top < rc.bottom {
                fill_solid(
                    dc,
                    RECT {
                        left: rc.left,
                        top: empty_top,
                        right: rc.right,
                        bottom: rc.bottom,
                    },
                    palette_card_color(dark != 0),
                );
            }
        }
        return LRESULT(1);
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

unsafe fn draw_toggle_face(hwnd: HWND, dc: HDC, rc: RECT, dark: bool) {
    fill_solid(dc, rc, palette_card_color(dark));
    let dpi = GetDpiForWindow(hwnd) as i32;
    let px = |n: i32| (n * dpi + 48) / 96;
    let focus = GetFocus() == hwnd;
    let on = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) & 1) != 0;
    let h = px(19).min(rc.bottom - 2).max(4);
    let width = px(33);
    let x = rc.right - width - px(2);
    let y = (rc.bottom - h) / 2;
    let track = if on {
        rgb(48, 117, 248)
    } else if dark {
        rgb(96, 96, 102)
    } else {
        rgb(185, 186, 192)
    };
    rounded(
        dc,
        RECT {
            left: x,
            top: y,
            right: x + width,
            bottom: y + h,
        },
        h / 2,
        track,
        if focus { palette_accent(dark) } else { track },
    );
    let left = if on { x + width - h } else { x };
    let inset = px(2);
    let white = rgb(255, 255, 255);
    rounded(
        dc,
        RECT {
            left: left + inset,
            top: y + inset,
            right: left + h - inset,
            bottom: y + h - inset,
        },
        h / 2,
        white,
        white,
    );
    let mut bounds = rc;
    bounds.right = x - px(6);
    let ink = if focus {
        palette_accent(dark)
    } else {
        palette_text_primary(dark)
    };
    let value = get_edit_text(hwnd);
    let mut label: Vec<_> = value.encode_utf16().collect();
    let font = SendMessageW(hwnd, WM_GETFONT, None, None);
    let old = SelectObject(dc, HGDIOBJ(font.0 as *mut c_void));
    SetTextColor(dc, ink);
    SetBkMode(dc, TRANSPARENT);
    let _ = DrawTextW(
        dc,
        &mut label,
        &mut bounds,
        DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
    let _ = SelectObject(dc, old);
}

unsafe fn toggle_and_notify(hwnd: HWND) {
    let cur = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, (cur & !2) ^ 1);
    let _ = InvalidateRect(Some(hwnd), None, false);
    if let Ok(parent) = GetParent(hwnd) {
        let id = GetDlgCtrlID(hwnd) as usize;
        let _ = SendMessageW(
            parent,
            WM_COMMAND,
            Some(WPARAM(id)),
            Some(LPARAM(hwnd.0 as isize)),
        );
    }
}

unsafe extern "system" fn toggle_face(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    dark: usize,
) -> LRESULT {
    match msg {
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(toggle_face), id);
            DefSubclassProc(hwnd, msg, wp, lp)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEMOVE | WM_MOUSELEAVE => LRESULT(0),
        WM_GETDLGCODE => LRESULT(DLGC_BUTTON as isize),
        BM_SETSTYLE => LRESULT(0),
        BM_GETCHECK => LRESULT(((GetWindowLongPtrW(hwnd, GWLP_USERDATA) & 1) != 0) as isize),
        BM_SETCHECK => {
            let cur = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
            let next = (cur & !1) | if wp.0 != 0 { 1 } else { 0 };
            if next != cur {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, next);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            if !IsWindowEnabled(hwnd).as_bool() {
                return LRESULT(0);
            }
            let _ = SetFocus(Some(hwnd));
            let _ = SetCapture(hwnd);
            let cur = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cur | 2);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let cur = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
            let was_pressed = (cur & 2) != 0;
            if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
            if was_pressed {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, cur & !2);
                let pt = POINT {
                    x: (lp.0 & 0xFFFF) as i16 as i32,
                    y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                if PtInRect(&rc, pt).as_bool() && IsWindowEnabled(hwnd).as_bool() {
                    toggle_and_notify(hwnd);
                } else {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let cur = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
            if (cur & 2) != 0 {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, cur & !2);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 == VK_SPACE.0 as usize => {
            if IsWindowEnabled(hwnd).as_bool() && (lp.0 & (1 << 30)) == 0 {
                let cur = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, cur | 2);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_KEYUP if wp.0 == VK_SPACE.0 as usize => {
            let cur = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
            if (cur & 2) != 0 {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, cur & !2);
                if IsWindowEnabled(hwnd).as_bool() {
                    toggle_and_notify(hwnd);
                } else {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        BM_CLICK => {
            if IsWindowEnabled(hwnd).as_bool() {
                toggle_and_notify(hwnd);
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            let cur = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
            if (cur & 2) != 0 {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, cur & !2);
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_ENABLE | WM_SETTEXT | WM_UPDATEUISTATE => {
            let res = DefSubclassProc(hwnd, msg, wp, lp);
            let _ = InvalidateRect(Some(hwnd), None, false);
            res
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            paint_buffered_local(dc, rc, |buf, local| {
                draw_toggle_face(hwnd, buf, local, dark != 0);
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_PRINTCLIENT => {
            let dc = HDC(wp.0 as *mut c_void);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            paint_buffered_local(dc, rc, |buf, local| {
                draw_toggle_face(hwnd, buf, local, dark != 0);
            });
            LRESULT(0)
        }
        _ => DefSubclassProc(hwnd, msg, wp, lp),
    }
}

unsafe fn draw_combo_face(hwnd: HWND, dc: HDC, rc: RECT, dark: bool) {
    fill_solid(dc, rc, palette_card_color(dark));
    let dpi = GetDpiForWindow(hwnd) as i32;
    let px = |n: i32| (n * dpi + 48) / 96;
    let mut bounds = rc;
    let mid = rc.bottom / 2;
    let focus = GetFocus() == hwnd;
    let open = SendMessageW(hwnd, CB_GETDROPPEDSTATE, None, None).0 != 0;
    let fill = palette_muted_fill(dark);
    let edge = if focus || open {
        palette_accent(dark)
    } else {
        fill
    };
    rounded(dc, rc, px(7), fill, edge);
    let x = rc.right - px(14);
    stroke(dc, px(1), palette_text_muted(dark), || {
        line(dc, x - px(4), mid - px(2), x, mid + px(2));
        line(dc, x, mid + px(2), x + px(4) + 1, mid - px(2) - 1);
    });
    bounds.left += px(9);
    bounds.right -= px(25);
    // Keep the recommended marker in the drop-down without clipping the current value.
    let value = get_edit_text(hwnd);
    let visible = if GetDlgCtrlID(hwnd) as usize == ID_CTRL_SCALE_COMBO {
        value.split_whitespace().next().unwrap_or_default()
    } else {
        &value
    };
    let mut label: Vec<_> = visible.encode_utf16().collect();
    let font = SendMessageW(hwnd, WM_GETFONT, None, None);
    let old = SelectObject(dc, HGDIOBJ(font.0 as *mut c_void));
    SetTextColor(dc, palette_text_primary(dark));
    SetBkMode(dc, TRANSPARENT);
    let _ = DrawTextW(
        dc,
        &mut label,
        &mut bounds,
        DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
    let _ = SelectObject(dc, old);
}

unsafe fn paint_combo_now(hwnd: HWND, dark: bool) {
    if !IsWindowVisible(hwnd).as_bool() {
        return;
    }
    let dc = GetDC(Some(hwnd));
    if dc.is_invalid() {
        return;
    }
    let mut rc = RECT::default();
    if GetClientRect(hwnd, &mut rc).is_ok() {
        paint_buffered_local(dc, rc, |buf, local| {
            draw_combo_face(hwnd, buf, local, dark);
        });
    }
    let _ = ReleaseDC(Some(hwnd), dc);
    let _ = ValidateRect(Some(hwnd), None);
}

// Only replace the closed face. The native combo popup, keyboard navigation and notifications
// still belong to Win32.
unsafe extern "system" fn combo_face(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    dark: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        let _ = RemoveWindowSubclass(hwnd, Some(combo_face), id);
        return DefSubclassProc(hwnd, msg, wp, lp);
    }
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if matches!(msg, WM_MOUSEMOVE | WM_MOUSELEAVE)
        && SendMessageW(hwnd, CB_GETDROPPEDSTATE, None, None).0 == 0
    {
        return LRESULT(0);
    }
    if msg == WM_PAINT {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        paint_buffered_local(dc, rc, |buf, local| {
            draw_combo_face(hwnd, buf, local, dark != 0);
        });
        let _ = EndPaint(hwnd, &ps);
        return LRESULT(0);
    }
    if msg == WM_PRINTCLIENT {
        let dc = HDC(wp.0 as *mut c_void);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        paint_buffered_local(dc, rc, |buf, local| {
            draw_combo_face(hwnd, buf, local, dark != 0);
        });
        return LRESULT(0);
    }
    let result = DefSubclassProc(hwnd, msg, wp, lp);
    if matches!(
        msg,
        WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_LBUTTONDBLCLK
            | WM_KILLFOCUS
            | WM_SETFOCUS
            | WM_KEYDOWN
            | WM_KEYUP
            | WM_SETTEXT
            | WM_ENABLE
            | WM_CAPTURECHANGED
            | WM_COMMAND
            | CB_SETCURSEL
            | CB_RESETCONTENT
            | CB_SHOWDROPDOWN
    ) {
        paint_combo_now(hwnd, dark != 0);
    }
    result
}
