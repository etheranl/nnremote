//! Native controls keep their keyboard and accessibility behavior. The parent draws only
//! the card surfaces, the empty illustration, status badge and push-button faces.
use super::*;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    CreatePen, DrawFocusRect, DrawTextW, Ellipse, GetMonitorInfoW, GetTextExtentPoint32W, LineTo,
    MonitorFromWindow, MoveToEx, RoundRect, SelectObject, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, MONITORINFO, MONITOR_DEFAULTTONEAREST, PS_SOLID,
};
use windows::Win32::Graphics::GdiPlus as gdip;
use windows::Win32::UI::Controls::{
    SetWindowTheme, DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_HOTLIGHT, ODS_NOFOCUSRECT,
    ODS_SELECTED,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, SetWindowPos, DI_NORMAL, HICON, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, WINDOW_STYLE, WM_GETFONT,
};

const BRAND_WORDMARK_LIGHT_PNG: &[u8] =
    include_bytes!("../../../../../assets/logo/nnremote-brand-text-light.png");
const BRAND_WORDMARK_DARK_PNG: &[u8] =
    include_bytes!("../../../../../assets/logo/nnremote-brand-text-dark.png");

/// 使用 GDI+ 双三次高质量抗锯齿绘制固定品牌字标图（零系统字体依赖，跨平台视觉完全一致）。
unsafe fn draw_brand_wordmark(dc: HDC, rc: RECT, dark: bool) {
    let bytes = if dark {
        BRAND_WORDMARK_DARK_PNG
    } else {
        BRAND_WORDMARK_LIGHT_PNG
    };
    let Some(stream) = SHCreateMemStream(Some(bytes)) else {
        return;
    };
    let mut bitmap: *mut gdip::GpBitmap = std::ptr::null_mut();
    if gdip::GdipCreateBitmapFromStream(&stream, &mut bitmap) != gdip::Ok || bitmap.is_null() {
        return;
    }
    let mut graphics: *mut gdip::GpGraphics = std::ptr::null_mut();
    if gdip::GdipCreateFromHDC(dc, &mut graphics) == gdip::Ok && !graphics.is_null() {
        let _ = gdip::GdipSetInterpolationMode(graphics, gdip::InterpolationModeHighQualityBicubic);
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
    let _ = gdip::GdipDisposeImage(bitmap.cast());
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

impl Metrics {
    pub(super) fn rc(self, (x, y, w, h): Slot) -> RECT {
        RECT {
            left: self.px(x),
            top: self.px(y),
            right: self.px(x + w),
            bottom: self.px(y + h),
        }
    }

    pub(super) unsafe fn place(self, hwnd: HWND, show: bool, slot: Slot, font: HFONT) {
        let flags = SWP_NOACTIVATE | SWP_NOZORDER;
        if !show {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                flags | SWP_NOMOVE | SWP_NOSIZE | SWP_HIDEWINDOW,
            );
            return;
        }
        let rc = self.rc(slot);
        if slot.3 >= 150
            && matches!(
                GetDlgCtrlID(hwnd) as usize,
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
        {
            use windows::Win32::UI::WindowsAndMessaging::CB_SETITEMHEIGHT;
            let _ = SendMessageW(
                hwnd,
                CB_SETITEMHEIGHT,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(self.px(24) as isize)),
            );
        }
        if SendMessageW(hwnd, WM_GETFONT, None, None).0 != font.0 as isize {
            let _ = SendMessageW(
                hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(0)),
            );
        }
        let _ = SetWindowPos(
            hwnd,
            None,
            rc.left,
            rc.top,
            rc.right - rc.left,
            rc.bottom - rc.top,
            flags | SWP_SHOWWINDOW,
        );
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
        for &ctrl in controls {
            let theme = if self.dark {
                windows_core::w!("DarkMode_Explorer")
            } else {
                windows_core::w!("Explorer")
            };
            let _ = SetWindowTheme(ctrl, theme, PCWSTR::null());
            let id = GetDlgCtrlID(ctrl) as usize;
            if matches!(
                id,
                ID_CTRL_SAVED_LIST | ID_CTRL_WIN_LIST | ID_SET_HOST_AUTH_LIST
            ) {
                continue;
            }
            let combo = matches!(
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
            );
            let _ = windows::Win32::UI::Shell::SetWindowSubclass(
                ctrl,
                Some(preference_face),
                if combo { 1 } else { 2 },
                self.dark as usize,
            );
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
    let dc = item.hDC;
    let id = item.CtlID as usize;
    let mut rc = item.rcItem;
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
    let background = if nav || toolbar {
        pal.canvas_brush
    } else if id == ID_CTRL_PASTE_BTN {
        pal.field_brush
    } else {
        pal.card_brush
    };
    FillRect(dc, &rc, background);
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
    rounded(dc, rc, m.px(round), fill, edge);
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
    if (item.itemState.0 & ODS_FOCUS.0 != 0) && (item.itemState.0 & ODS_NOFOCUSRECT.0 == 0) {
        let inset = m.px(4);
        let rc = item.rcItem;
        let _ = DrawFocusRect(
            dc,
            &RECT {
                left: inset,
                top: inset,
                right: rc.right - inset,
                bottom: rc.bottom - inset,
            },
        );
    }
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

pub(super) unsafe fn paint_home(dc: HDC, state: &ControlWndState) {
    let m = state.metrics;
    let p = &state.palette;
    let mode = state.mode;
    let c = Cards::new(m, mode);
    let _ = DrawIconEx(
        dc,
        m.px(c.left),
        m.px(17),
        app_icon(),
        m.px(22),
        m.px(22),
        0,
        None,
        DI_NORMAL,
    );
    draw_brand_wordmark(dc, m.rc((c.left + 30, 19, 106, 18)), p.dark);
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
    for x in [c.left, c.right] {
        card(dc, m, (x, c.top, c.width, c.bottom - c.top), p);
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
    let center = c.left + c.width / 2;
    if mode.sharing && !mode.expired {
        if let Some(qr) = &state.cached_qr {
            qr_code(
                dc,
                m.rc((center - c.qr_size / 2, c.qr_top, c.qr_size, c.qr_size)),
                qr,
                m,
            );
        }
    } else {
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
    if mode.pairing() {
        let x = c.right + 20;
        let w = c.width - 40 - connect_width(state.lang) - 8;
        let focus = state
            .widgets
            .as_ref()
            .is_some_and(|ui| GetFocus() == ui.ctrl_ticket_edit);
        let border = if focus {
            p.accent()
        } else if p.dark {
            rgb(79, 79, 84)
        } else {
            rgb(222, 222, 227)
        };
        rounded(
            dc,
            m.rc((x, c.top + 70, w, 38)),
            m.px(10),
            p.field(),
            border,
        );
    }
}

pub(super) unsafe fn list_item(
    lp: LPARAM,
    m: Metrics,
    p: &FluentPalette,
    fonts: &Fonts,
) -> LRESULT {
    let item = &*(lp.0 as *const DRAWITEMSTRUCT);
    let dc = item.hDC;
    let mut rc = item.rcItem;
    FillRect(dc, &rc, p.card_brush);
    if item.itemID == u32::MAX {
        return LRESULT(1);
    }
    let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
    let saved = item.CtlID as usize == ID_CTRL_SAVED_LIST;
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
    use windows::Win32::Graphics::Gdi::{DT_LEFT, DT_RIGHT};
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
    if item.itemState.0 & ODS_FOCUS.0 != 0 && item.itemState.0 & ODS_NOFOCUSRECT.0 == 0 {
        let _ = DrawFocusRect(dc, &rc);
    }
    LRESULT(1)
}

// Only replace the closed face. The native combo popup, accessible checkbox state,
// hit-testing, Space/arrow keys and all notifications still belong to Win32.
unsafe extern "system" fn preference_face(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    kind: usize,
    dark: usize,
) -> LRESULT {
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        CB_GETDROPPEDSTATE, CB_SHOWDROPDOWN, WM_ENABLE, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONUP,
        WM_NCDESTROY, WM_PRINTCLIENT, WM_SETFOCUS, WM_SETTEXT,
    };
    if msg == WM_NCDESTROY {
        let _ = RemoveWindowSubclass(hwnd, Some(preference_face), kind);
        return DefSubclassProc(hwnd, msg, wp, lp);
    }
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if msg != WM_PAINT && msg != WM_PRINTCLIENT {
        let result = DefSubclassProc(hwnd, msg, wp, lp);
        if matches!(
            msg,
            WM_KILLFOCUS
                | WM_SETFOCUS
                | WM_LBUTTONUP
                | WM_KEYUP
                | WM_SETTEXT
                | WM_ENABLE
                | BM_SETCHECK
                | CB_SETCURSEL
                | CB_SHOWDROPDOWN
        ) {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        return result;
    }
    let mut ps = PAINTSTRUCT::default();
    let dc = if msg == WM_PRINTCLIENT {
        HDC(wp.0 as *mut c_void)
    } else {
        BeginPaint(hwnd, &mut ps)
    };
    let p = FluentPalette::new(dark != 0);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    FillRect(dc, &rc, p.card_brush);
    let dpi = GetDpiForWindow(hwnd) as i32;
    let px = |n: i32| (n * dpi + 48) / 96;
    let mut bounds = rc;
    let mid = rc.bottom / 2;
    let focus = GetFocus() == hwnd;
    let combo = kind == 1;
    let mut ink = p.text_primary;
    if combo {
        let open = SendMessageW(hwnd, CB_GETDROPPEDSTATE, None, None).0 != 0;
        let fill = p.muted_fill();
        let edge = if focus || open { p.accent() } else { fill };
        rounded(dc, rc, px(7), fill, edge);
        let x = rc.right - px(14);
        stroke(dc, px(1), p.text_muted, || {
            line(dc, x - px(4), mid - px(2), x, mid + px(2));
            line(dc, x, mid + px(2), x + px(4) + 1, mid - px(2) - 1);
        });
        bounds.left += px(9);
        bounds.right -= px(25);
    } else {
        let on = is_checked(hwnd);
        let h = px(19).min(rc.bottom - 2).max(4);
        let width = px(33);
        let x = rc.right - width - px(2);
        let y = (rc.bottom - h) / 2;
        let track = if on {
            rgb(48, 117, 248)
        } else if p.dark {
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
            if focus { p.accent() } else { track },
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
        bounds.right = x - px(6);
        if focus {
            ink = p.accent();
        }
    }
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
    SetTextColor(dc, ink);
    SetBkMode(dc, TRANSPARENT);
    let _ = DrawTextW(
        dc,
        &mut label,
        &mut bounds,
        DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
    let _ = SelectObject(dc, old);
    p.dispose();
    if msg != WM_PRINTCLIENT {
        let _ = EndPaint(hwnd, &ps);
    }
    LRESULT(0)
}
