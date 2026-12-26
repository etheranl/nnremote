//! 独立远端应用原生 Windows 窗口（每远端应用 1 个独立 `HWND`）：
//! - 通过 `SHGetPropertyStoreForWindow` 写入唯一 `System.AppUserModel.ID`，使每个远端应用拥有**独立 Windows 任务栏图标**；
//! - 使用 D3D11 `IDXGISwapChain1` + GPU `ID3D11VideoProcessor` 硬件缩放呈现解码帧（含 `DEVICE_REMOVED` 自动重建与 GDI 兜底）；
//! - 保留 0ms 本地 OS 硬件光标（`SetCursor` 切换形状），采集鼠标、滚轮、键盘（经 USB HID 规范化）与中文 IME（`WM_IME_COMPOSITION`）；
//! - 窗口拖拽缩放采用 200ms 防抖上报 `RemoteWindowEvent::Resized`。

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext,
    ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, D3D11_BIND_RENDER_TARGET, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISwapChain1, DXGI_ERROR_DEVICE_REMOVED,
    DXGI_ERROR_DEVICE_RESET, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, FillRect, GetStockObject, InvalidateRect, SetStretchBltMode,
    StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLACK_BRUSH, DIB_RGB_COLORS, HALFTONE,
    HBRUSH, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::Ime::{
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, GCS_RESULTSTR,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_SHIFT};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::Shell::PropertiesSystem::{
    IPropertyStore, SHGetPropertyStoreForWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowLongPtrW, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassW,
    SetCursor, SetTimer, SetWindowLongPtrW, SetWindowTextW, ShowWindow, TranslateMessage,
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, GWLP_USERDATA, IDC_ARROW, IDC_CROSS,
    IDC_HAND, IDC_IBEAM, IDC_SIZENS, IDC_SIZEWE, MSG, SW_SHOW, WM_APP, WM_CLOSE, WM_CREATE,
    WM_DESTROY, WM_DROPFILES, WM_IME_COMPOSITION, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WM_TIMER, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::Win32::Foundation::PROPERTYKEY;
use windows_core::{GUID, Interface, PCWSTR};

use crate::mf_codec::nv12_to_bgra_bt709;
use crate::types::{
    CursorKind, DecodedBgraFrame, DecodedPixelFormat, RemoteInputPacket, RemoteWindowEvent,
    WinViewScaleMode,
};

const WM_NN_NEW_FRAME: u32 = WM_APP + 10;
const WM_NN_CLOSE_SELF: u32 = WM_APP + 11;
const WM_NN_UPDATE_HUD: u32 = WM_APP + 12;
const RESIZE_TIMER_ID: usize = 0x5152;
const RESIZE_DEBOUNCE_MS: u32 = 200;

/// 标准 Windows Shell 属性键 `System.AppUserModel.ID` (`{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, 5`)。
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

static REGISTER_CLASS: Once = Once::new();

fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub type VkToHidFn = Arc<dyn Fn(u16, bool) -> Option<u32> + Send + Sync>;
pub type WindowEventCallback = Arc<dyn Fn(RemoteWindowEvent) + Send + Sync>;

/// 根据画面适配模式（等比适应 Fit / 铺满裁切 Fill / 1:1 原始像素）计算源裁剪矩形与目标绘制矩形。
fn compute_view_rects(
    dst_w: i32,
    dst_h: i32,
    src_w: i32,
    src_h: i32,
    mode: WinViewScaleMode,
) -> (RECT, RECT) {
    let dw = dst_w.max(1);
    let dh = dst_h.max(1);
    let sw = src_w.max(1);
    let sh = src_h.max(1);
    let full_src = RECT {
        left: 0,
        top: 0,
        right: sw,
        bottom: sh,
    };
    let full_dst = RECT {
        left: 0,
        top: 0,
        right: dw,
        bottom: dh,
    };
    match mode {
        WinViewScaleMode::Fit => {
            let dst_ar = (dw as f64) / (dh as f64);
            let src_ar = (sw as f64) / (sh as f64);
            let (out_w, out_h) = if src_ar > dst_ar {
                (dw, ((dw as f64) / src_ar).round().max(1.0) as i32)
            } else {
                (((dh as f64) * src_ar).round().max(1.0) as i32, dh)
            };
            let ox = (dw - out_w) / 2;
            let oy = (dh - out_h) / 2;
            (
                full_src,
                RECT {
                    left: ox,
                    top: oy,
                    right: ox + out_w,
                    bottom: oy + out_h,
                },
            )
        }
        WinViewScaleMode::Fill => {
            let dst_ar = (dw as f64) / (dh as f64);
            let src_ar = (sw as f64) / (sh as f64);
            let (crop_w, crop_h) = if src_ar > dst_ar {
                (((sh as f64) * dst_ar).round().max(1.0) as i32, sh)
            } else {
                (sw, ((sw as f64) / dst_ar).round().max(1.0) as i32)
            };
            let sx = (sw - crop_w) / 2;
            let sy = (sh - crop_h) / 2;
            (
                RECT {
                    left: sx,
                    top: sy,
                    right: sx + crop_w,
                    bottom: sy + crop_h,
                },
                full_dst,
            )
        }
        WinViewScaleMode::Original => {
            let (sx, scw, dx, dcw) = if sw <= dw {
                (0, sw, (dw - sw) / 2, sw)
            } else {
                ((sw - dw) / 2, dw, 0, dw)
            };
            let (sy, sch, dy, dch) = if sh <= dh {
                (0, sh, (dh - sh) / 2, sh)
            } else {
                ((sh - dh) / 2, dh, 0, dh)
            };
            (
                RECT {
                    left: sx,
                    top: sy,
                    right: sx + scw,
                    bottom: sy + sch,
                },
                RECT {
                    left: dx,
                    top: dy,
                    right: dx + dcw,
                    bottom: dy + dch,
                },
            )
        }
    }
}

/// 单个远端应用窗口句柄（线程安全提交新帧、光标形状与实时性能看板标题信息）。
pub struct RemoteWin32Window {
    hwnd_raw: Arc<Mutex<usize>>,
    latest_frame: Arc<Mutex<Option<DecodedBgraFrame>>>,
    cursor_code: Arc<AtomicU8>,
    view_scale_mode: Arc<AtomicU8>,
    hud_suffix: Arc<Mutex<String>>,
    closed: Arc<AtomicBool>,
    ui_thread: Option<JoinHandle<()>>,
}

impl RemoteWin32Window {
    pub fn open(
        window_epoch: u64,
        title: String,
        initial_width: u32,
        initial_height: u32,
        initial_scale_mode: WinViewScaleMode,
        vk_to_hid: VkToHidFn,
        on_event: WindowEventCallback,
    ) -> Result<Self, String> {
        let hwnd_raw = Arc::new(Mutex::new(0usize));
        let latest_frame = Arc::new(Mutex::new(None));
        let cursor_code = Arc::new(AtomicU8::new(0));
        let view_scale_mode = Arc::new(AtomicU8::new(initial_scale_mode.as_u8()));
        let hud_suffix = Arc::new(Mutex::new(String::new()));
        let closed = Arc::new(AtomicBool::new(false));

        let t_hwnd = Arc::clone(&hwnd_raw);
        let t_frame = Arc::clone(&latest_frame);
        let t_cursor = Arc::clone(&cursor_code);
        let t_scale = Arc::clone(&view_scale_mode);
        let t_hud = Arc::clone(&hud_suffix);
        let t_closed = Arc::clone(&closed);

        let ui_thread = thread::Builder::new()
            .name(format!("nn-remote-win-{window_epoch}"))
            .spawn(move || {
                run_remote_window_loop(
                    window_epoch,
                    title,
                    initial_width.clamp(320, 1920),
                    initial_height.clamp(220, 1200),
                    t_hwnd,
                    t_frame,
                    t_cursor,
                    t_scale,
                    t_hud,
                    t_closed,
                    vk_to_hid,
                    on_event,
                );
            })
            .map_err(|e| format!("创建远端窗口线程失败: {e}"))?;

        // 短暂等待窗口创建完毕获取 HWND
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if *hwnd_raw.lock().unwrap_or_else(|e| e.into_inner()) != 0
                || closed.load(Ordering::Acquire)
            {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }

        Ok(Self {
            hwnd_raw,
            latest_frame,
            cursor_code,
            view_scale_mode,
            hud_suffix,
            closed,
            ui_thread: Some(ui_thread),
        })
    }

    /// 零开销刷新远端窗口实时性能看板状态（空字符串代表隐藏 HUD，仅显示原始窗口名）。
    pub fn set_stats_hud(&self, suffix: &str) {
        if self.closed.load(Ordering::Relaxed) {
            return;
        }
        {
            let mut g = self.hud_suffix.lock().unwrap_or_else(|e| e.into_inner());
            if g.as_str() == suffix {
                return;
            }
            *g = suffix.to_string();
        }
        let raw = *self.hwnd_raw.lock().unwrap_or_else(|e| e.into_inner());
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(raw as *mut c_void)),
                    WM_NN_UPDATE_HUD,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    pub fn set_view_scale_mode(&self, mode: WinViewScaleMode) {
        self.view_scale_mode.store(mode.as_u8(), Ordering::Relaxed);
        let raw = *self.hwnd_raw.lock().unwrap_or_else(|e| e.into_inner());
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(raw as *mut c_void)),
                    WM_NN_NEW_FRAME,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    pub fn submit_frame(&self, frame: DecodedBgraFrame) {
        if self.closed.load(Ordering::Relaxed) {
            return;
        }
        {
            let mut guard = self.latest_frame.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(frame);
        }
        let raw = *self.hwnd_raw.lock().unwrap_or_else(|e| e.into_inner());
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut c_void)), WM_NN_NEW_FRAME, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// 0ms 本地硬件光标形状切换（绝不在主控窗口中叠加 1-RTT 软光标）。
    pub fn set_cursor_shape(&self, cursor: CursorKind, visible: bool, captured_in_video: bool) {
        let code = if captured_in_video || !visible {
            0
        } else {
            match cursor {
                CursorKind::Arrow => 0,
                CursorKind::IBeam => 1,
                CursorKind::Pointer => 2,
                CursorKind::ResizeEW => 3,
                CursorKind::ResizeNS => 4,
                CursorKind::Crosshair => 5,
            }
        };
        self.cursor_code.store(code, Ordering::Relaxed);
    }

    pub fn close(&mut self) {
        let raw = *self.hwnd_raw.lock().unwrap_or_else(|e| e.into_inner());
        if raw != 0 && !self.closed.load(Ordering::Acquire) {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(raw as *mut c_void)),
                    WM_NN_CLOSE_SELF,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        if let Some(t) = self.ui_thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for RemoteWin32Window {
    fn drop(&mut self) {
        self.close();
    }
}

/// D3D11 SwapChain + VideoProcessor 硬件缩放渲染上下文（失败或设备丢失时安全回退/重建）。
struct D3dPresenter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    vp_enum: Option<(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor, u32, u32)>,
    upload_tex: Option<(ID3D11Texture2D, u32, u32, DXGI_FORMAT)>,
    cached_in_view: Option<ID3D11VideoProcessorInputView>,
    back_w: u32,
    back_h: u32,
}

impl D3dPresenter {
    fn create(hwnd: HWND, width: u32, height: u32) -> Result<Self, String> {
        let feature_levels = [D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("渲染 D3D11CreateDevice 失败: {e}"))?;
        }
        let device = device.ok_or_else(|| "渲染 D3D11Device 为空".to_string())?;
        let context = context.ok_or_else(|| "渲染 D3D11DeviceContext 为空".to_string())?;
        let video_device: ID3D11VideoDevice = device
            .cast()
            .map_err(|e| format!("ID3D11VideoDevice 失败: {e}"))?;
        let video_context: ID3D11VideoContext = context
            .cast()
            .map_err(|e| format!("ID3D11VideoContext 失败: {e}"))?;

        let dxgi_dev: IDXGIDevice = device
            .cast()
            .map_err(|e| format!("IDXGIDevice 失败: {e}"))?;
        let adapter = unsafe { dxgi_dev.GetAdapter() }
            .map_err(|e| format!("GetAdapter 失败: {e}"))?;
        let factory: IDXGIFactory2 = unsafe { adapter.GetParent() }
            .map_err(|e| format!("GetParent IDXGIFactory2 失败: {e}"))?;

        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width.max(1),
            Height: height.max(1),
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };
        let swap_chain = unsafe {
            factory
                .CreateSwapChainForHwnd(&device, hwnd, &desc, None, None)
                .map_err(|e| format!("CreateSwapChainForHwnd 失败: {e}"))?
        };

        Ok(Self {
            device,
            context,
            swap_chain,
            video_device,
            video_context,
            vp_enum: None,
            upload_tex: None,
            cached_in_view: None,
            back_w: width.max(1),
            back_h: height.max(1),
        })
    }

    fn resize(&mut self, width: u32, height: u32) {
        let w = width.max(1);
        let h = height.max(1);
        if w == self.back_w && h == self.back_h {
            return;
        }
        unsafe {
            if self
                .swap_chain
                .ResizeBuffers(0, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))
                .is_ok()
            {
                self.back_w = w;
                self.back_h = h;
                self.vp_enum = None;
                self.cached_in_view = None;
            }
        }
    }

    fn present(&mut self, frame: &DecodedBgraFrame, mode: WinViewScaleMode) -> Result<(), bool> {
        let (tex_w, tex_h, dxgi_fmt, row_pitch, data_ptr) = match &frame.format {
            DecodedPixelFormat::Nv12 {
                coded_width,
                coded_height,
                data,
            } => (
                (*coded_width).max(2),
                (*coded_height).max(2),
                DXGI_FORMAT_NV12,
                *coded_width,
                data.as_ptr(),
            ),
            DecodedPixelFormat::Bgra { stride, data } => (
                frame.width.max(1),
                frame.height.max(1),
                DXGI_FORMAT_B8G8R8A8_UNORM,
                *stride,
                data.as_ptr(),
            ),
        };

        let need_tex = match self.upload_tex.as_ref() {
            Some((_, tw, th, fmt)) => *tw != tex_w || *th != tex_h || *fmt != dxgi_fmt,
            None => true,
        };
        if need_tex {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: tex_w,
                Height: tex_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: dxgi_fmt,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: if dxgi_fmt == DXGI_FORMAT_NV12 {
                    0
                } else {
                    D3D11_BIND_RENDER_TARGET.0 as u32
                },
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex = None;
            unsafe {
                if self.device.CreateTexture2D(&desc, None, Some(&mut tex)).is_err() {
                    return Err(false);
                }
            }
            let Some(tex) = tex else {
                return Err(false);
            };
            self.upload_tex = Some((tex, tex_w, tex_h, dxgi_fmt));
            self.vp_enum = None;
            self.cached_in_view = None;
        }

        if self.vp_enum.is_none() {
            let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputWidth: tex_w,
                InputHeight: tex_h,
                OutputWidth: self.back_w,
                OutputHeight: self.back_h,
                ..Default::default()
            };
            unsafe {
                let Ok(vpe) = self.video_device.CreateVideoProcessorEnumerator(&content_desc) else {
                    return Err(false);
                };
                let Ok(vp) = self.video_device.CreateVideoProcessor(&vpe, 0) else {
                    return Err(false);
                };
                self.vp_enum = Some((vpe, vp, tex_w, tex_h));
                self.cached_in_view = None;
            }
        }

        let (tex, _, _, _) = self.upload_tex.as_ref().ok_or(false)?;
        let (vpe, vp, _, _) = self.vp_enum.as_ref().ok_or(false)?;

        if self.cached_in_view.is_none() {
            let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
            };
            let mut in_view = None;
            unsafe {
                if self
                    .video_device
                    .CreateVideoProcessorInputView(tex, vpe, &in_desc, Some(&mut in_view))
                    .is_err()
                {
                    return Err(false);
                }
            }
            self.cached_in_view = in_view;
        }
        let in_view = self.cached_in_view.as_ref().ok_or(false)?;

        unsafe {
            self.context.UpdateSubresource(
                tex,
                0,
                None,
                data_ptr as *const c_void,
                row_pitch,
                0,
            );
            // GPU 硬件裁剪 16px 对齐边缘，并按 Fit / Fill / 1:1 渲染到目标矩形
            let vis_w = frame.width.min(tex_w) as i32;
            let vis_h = frame.height.min(tex_h) as i32;
            let (src_rect, dst_rect) =
                compute_view_rects(self.back_w as i32, self.back_h as i32, vis_w, vis_h, mode);
            self.video_context
                .VideoProcessorSetStreamSourceRect(vp, 0, true, Some(&src_rect));
            self.video_context
                .VideoProcessorSetStreamDestRect(vp, 0, true, Some(&dst_rect));

            let Ok(back_buf) = self.swap_chain.GetBuffer::<ID3D11Texture2D>(0) else {
                return Err(true);
            };
            let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut out_view = None;
            if self
                .video_device
                .CreateVideoProcessorOutputView(&back_buf, vpe, &out_desc, Some(&mut out_view))
                .is_err()
            {
                return Err(false);
            }

            let streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(Some(in_view.clone())),
                ..Default::default()
            }];
            let blt_res = self
                .video_context
                .VideoProcessorBlt(vp, out_view.as_ref(), 0, &streams);
            // 显式释放 ManuallyDrop COM 引用，彻底消除每帧 VideoProcessorInputView 引用计数泄漏！
            let [stream] = streams;
            let _ = std::mem::ManuallyDrop::into_inner(stream.pInputSurface);
            if blt_res.is_err() {
                return Err(false);
            }

            let hr = self.swap_chain.Present(0, DXGI_PRESENT(0));
            if hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET {
                return Err(true);
            }
        }
        Ok(())
    }
}

struct WindowState {
    window_epoch: u64,
    base_title: String,
    latest_frame: Arc<Mutex<Option<DecodedBgraFrame>>>,
    cursor_code: Arc<AtomicU8>,
    view_scale_mode: Arc<AtomicU8>,
    hud_suffix: Arc<Mutex<String>>,
    vk_to_hid: VkToHidFn,
    on_event: WindowEventCallback,
    presenter: Option<D3dPresenter>,
    pending_resize: Option<(u32, u32)>,
}

/// 为当前独立远端窗口写入唯一 `System.AppUserModel.ID`，实现任务栏独立图标分组。
unsafe fn apply_independent_taskbar_app_id(hwnd: HWND, window_epoch: u64) {
    if let Ok(store) = SHGetPropertyStoreForWindow::<IPropertyStore>(hwnd) {
        let app_id = format!("dev.nnremote.remote.{window_epoch}");
        let prop = PROPVARIANT::from(app_id.as_str());
        let _ = store.SetValue(&PKEY_APP_USER_MODEL_ID, &prop);
        let _ = store.Commit();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_remote_window_loop(
    window_epoch: u64,
    title: String,
    initial_width: u32,
    initial_height: u32,
    hwnd_slot: Arc<Mutex<usize>>,
    latest_frame: Arc<Mutex<Option<DecodedBgraFrame>>>,
    cursor_code: Arc<AtomicU8>,
    view_scale_mode: Arc<AtomicU8>,
    hud_suffix: Arc<Mutex<String>>,
    closed: Arc<AtomicBool>,
    vk_to_hid: VkToHidFn,
    on_event: WindowEventCallback,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class_name = to_wide_z("NNRemoteChildWindowClass");

        REGISTER_CLASS.call_once(|| {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(remote_wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        });

        let state = Box::new(WindowState {
            window_epoch,
            base_title: title.clone(),
            latest_frame,
            cursor_code,
            view_scale_mode,
            hud_suffix,
            vk_to_hid,
            on_event: Arc::clone(&on_event),
            presenter: None,
            pending_resize: None,
        });
        let state_ptr = Box::into_raw(state);

        let title_w = to_wide_z(&title);
        let Ok(hwnd) = CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            initial_width as i32,
            initial_height as i32,
            None,
            None,
            Some(hinst.into()),
            Some(state_ptr as *const c_void),
        ) else {
            drop(Box::from_raw(state_ptr));
            closed.store(true, Ordering::Release);
            return;
        };

        apply_independent_taskbar_app_id(hwnd, window_epoch);

        if let Some(st) = state_ptr.as_mut() {
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let cw = (rc.right - rc.left).max(1) as u32;
            let ch = (rc.bottom - rc.top).max(1) as u32;
            st.presenter = D3dPresenter::create(hwnd, cw, ch).ok();
        }

        *hwnd_slot.lock().unwrap_or_else(|e| e.into_inner()) = hwnd.0 as usize;
        let _ = ShowWindow(hwnd, SW_SHOW);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        *hwnd_slot.lock().unwrap_or_else(|e| e.into_inner()) = 0;
        closed.store(true, Ordering::Release);
        (on_event)(RemoteWindowEvent::Closed { window_epoch });
    }
}

fn normalized_mouse(hwnd: HWND, lparam: LPARAM, state: &WindowState) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let dw = (rc.right - rc.left).max(1);
    let dh = (rc.bottom - rc.top).max(1);
    let (src_w, src_h) = state
        .latest_frame
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|f| (f.width.max(1) as i32, f.height.max(1) as i32))
        .unwrap_or((dw, dh));
    let mode = WinViewScaleMode::from_u8(state.view_scale_mode.load(Ordering::Relaxed));
    let (src_r, dst_r) = compute_view_rects(dw, dh, src_w, src_h, mode);
    let u = ((x - dst_r.left as f32) / (dst_r.right - dst_r.left).max(1) as f32).clamp(0.0, 1.0);
    let v = ((y - dst_r.top as f32) / (dst_r.bottom - dst_r.top).max(1) as f32).clamp(0.0, 1.0);
    let sx = (src_r.left as f32) + u * ((src_r.right - src_r.left) as f32);
    let sy = (src_r.top as f32) + v * ((src_r.bottom - src_r.top) as f32);
    (
        (sx / (src_w as f32)).clamp(0.0, 1.0),
        (sy / (src_h as f32)).clamp(0.0, 1.0),
    )
}

unsafe extern "system" fn remote_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        DragAcceptFiles(hwnd, true);
        return LRESULT(0);
    }

    let ptr_val = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if ptr_val == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *(ptr_val as *mut WindowState);

    match msg {
        WM_NN_UPDATE_HUD => {
            let suffix = state
                .hud_suffix
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let full = if suffix.is_empty() {
                state.base_title.clone()
            } else {
                format!("{}  —  {suffix}", state.base_title)
            };
            let wide = to_wide_z(&full);
            let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
            LRESULT(0)
        }
        WM_NN_NEW_FRAME => {
            let frame_opt = state
                .latest_frame
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(frame) = frame_opt {
                let mode = WinViewScaleMode::from_u8(state.view_scale_mode.load(Ordering::Relaxed));
                let mut need_gdi_fallback = true;
                if let Some(ref mut pres) = state.presenter {
                    match pres.present(&frame, mode) {
                        Ok(()) => need_gdi_fallback = false,
                        Err(device_lost) => {
                            if device_lost {
                                let mut rc = RECT::default();
                                let _ = GetClientRect(hwnd, &mut rc);
                                state.presenter = D3dPresenter::create(
                                    hwnd,
                                    (rc.right - rc.left).max(1) as u32,
                                    (rc.bottom - rc.top).max(1) as u32,
                                )
                                .ok();
                            }
                        }
                    }
                }
                if need_gdi_fallback {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if let Some(frame) = state
                .latest_frame
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let dst_w = (rc.right - rc.left).max(1);
                let dst_h = (rc.bottom - rc.top).max(1);
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: frame.width as i32,
                        biHeight: -(frame.height as i32), // top-down BGRA
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let bgra_fallback: Vec<u8>;
                let bgra_ptr = match &frame.format {
                    DecodedPixelFormat::Bgra { data, .. } => data.as_ptr(),
                    DecodedPixelFormat::Nv12 {
                        coded_width,
                        coded_height,
                        data,
                    } => {
                        bgra_fallback = nv12_to_bgra_bt709(
                            data,
                            *coded_width,
                            *coded_height,
                            frame.width,
                            frame.height,
                        );
                        bgra_fallback.as_ptr()
                    }
                };
                let mode = WinViewScaleMode::from_u8(state.view_scale_mode.load(Ordering::Relaxed));
                let (src_r, dst_r) =
                    compute_view_rects(dst_w, dst_h, frame.width as i32, frame.height as i32, mode);
                let black = HBRUSH(GetStockObject(BLACK_BRUSH).0);
                let _ = FillRect(hdc, &rc, black);
                SetStretchBltMode(hdc, HALFTONE);
                StretchDIBits(
                    hdc,
                    dst_r.left,
                    dst_r.top,
                    dst_r.right - dst_r.left,
                    dst_r.bottom - dst_r.top,
                    src_r.left,
                    frame.height as i32 - src_r.bottom,
                    src_r.right - src_r.left,
                    src_r.bottom - src_r.top,
                    Some(bgra_ptr as *const c_void),
                    &bmi,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if w > 0 && h > 0 {
                if let Some(ref mut pres) = state.presenter {
                    pres.resize(w, h);
                }
                state.pending_resize = Some((w, h));
                let _ = SetTimer(Some(hwnd), RESIZE_TIMER_ID, RESIZE_DEBOUNCE_MS, None);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == RESIZE_TIMER_ID => {
            let _ = KillTimer(Some(hwnd), RESIZE_TIMER_ID);
            if let Some((w, h)) = state.pending_resize.take() {
                (state.on_event)(RemoteWindowEvent::Resized {
                    window_epoch: state.window_epoch,
                    logical_width: w,
                    logical_height: h,
                });
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit = (lparam.0 & 0xFFFF) as u16;
            if hit == 1 {
                // HTCLIENT: 使用 0ms 本地原生硬件光标
                let cur_res = match state.cursor_code.load(Ordering::Relaxed) {
                    1 => IDC_IBEAM,
                    2 => IDC_HAND,
                    3 => IDC_SIZEWE,
                    4 => IDC_SIZENS,
                    5 => IDC_CROSS,
                    _ => IDC_ARROW,
                };
                if let Ok(hcur) = LoadCursorW(None, cur_res) {
                    SetCursor(Some(hcur));
                }
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let (nx, ny) = normalized_mouse(hwnd, lparam, state);
            (state.on_event)(RemoteWindowEvent::Input {
                window_epoch: state.window_epoch,
                event: RemoteInputPacket::MouseMove {
                    norm_x: nx,
                    norm_y: ny,
                },
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            let (nx, ny) = normalized_mouse(hwnd, lparam, state);
            let btn = match msg {
                WM_RBUTTONDOWN => 2,
                WM_MBUTTONDOWN => 3,
                _ => 1,
            };
            (state.on_event)(RemoteWindowEvent::Input {
                window_epoch: state.window_epoch,
                event: RemoteInputPacket::MouseDown {
                    button: btn,
                    norm_x: nx,
                    norm_y: ny,
                },
            });
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
            let (nx, ny) = normalized_mouse(hwnd, lparam, state);
            let btn = match msg {
                WM_RBUTTONUP => 2,
                WM_MBUTTONUP => 3,
                _ => 1,
            };
            (state.on_event)(RemoteWindowEvent::Input {
                window_epoch: state.window_epoch,
                event: RemoteInputPacket::MouseUp {
                    button: btn,
                    norm_x: nx,
                    norm_y: ny,
                },
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let delta = ((wparam.0 >> 16) as u16 as i16) as f32 / 12.0;
            let (dx, dy) = if msg == WM_MOUSEHWHEEL {
                (delta, 0.0)
            } else {
                (0.0, delta)
            };
            (state.on_event)(RemoteWindowEvent::Input {
                window_epoch: state.window_epoch,
                event: RemoteInputPacket::Scroll {
                    delta_x: dx,
                    delta_y: dy,
                    norm_x: 0.5,
                    norm_y: 0.5,
                },
            });
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam.0 as u16;
            // Ctrl + Shift + O：本地切换 Parsec 风格实时性能看板（紧凑 / 详细 / 隐藏），不转发至远端电脑
            if vk == 0x4F
                && GetKeyState(VK_CONTROL.0 as i32) < 0
                && GetKeyState(VK_SHIFT.0 as i32) < 0
            {
                (state.on_event)(RemoteWindowEvent::CycleStatsOverlayMode {
                    window_epoch: state.window_epoch,
                });
                return LRESULT(0);
            }
            let extended = ((lparam.0 >> 24) & 1) != 0;
            if let Some(hid) = (state.vk_to_hid)(vk, extended) {
                (state.on_event)(RemoteWindowEvent::Input {
                    window_epoch: state.window_epoch,
                    event: RemoteInputPacket::KeyDown { hid },
                });
            }
            LRESULT(0)
        }
        WM_KEYUP | WM_SYSKEYUP => {
            let vk = wparam.0 as u16;
            let extended = ((lparam.0 >> 24) & 1) != 0;
            if let Some(hid) = (state.vk_to_hid)(vk, extended) {
                (state.on_event)(RemoteWindowEvent::Input {
                    window_epoch: state.window_epoch,
                    event: RemoteInputPacket::KeyUp { hid },
                });
            }
            LRESULT(0)
        }
        WM_IME_COMPOSITION if (lparam.0 as u32 & GCS_RESULTSTR.0) != 0 => {
            let himc = ImmGetContext(hwnd);
            if !himc.is_invalid() {
                let bytes_len = ImmGetCompositionStringW(himc, GCS_RESULTSTR, None, 0);
                if bytes_len > 0 {
                    let mut buf = vec![0u16; (bytes_len as usize) / 2];
                    let _ = ImmGetCompositionStringW(
                        himc,
                        GCS_RESULTSTR,
                        Some(buf.as_mut_ptr() as *mut c_void),
                        bytes_len as u32,
                    );
                    let text = String::from_utf16_lossy(&buf);
                    if !text.is_empty() {
                        (state.on_event)(RemoteWindowEvent::Input {
                            window_epoch: state.window_epoch,
                            event: RemoteInputPacket::ImeCommit { utf8: text },
                        });
                    }
                }
                let _ = ImmReleaseContext(hwnd, himc);
            }
            LRESULT(0)
        }
        WM_DROPFILES => {
            let hdrop = HDROP(wparam.0 as *mut c_void);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            let mut paths = Vec::new();
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len > 0 {
                    let mut buf = vec![0u16; (len as usize) + 1];
                    let got = DragQueryFileW(hdrop, i, Some(&mut buf));
                    if got > 0 {
                        let p = String::from_utf16_lossy(&buf[..got as usize]);
                        if std::path::Path::new(&p).is_file() {
                            paths.push(p);
                        }
                    }
                }
            }
            DragFinish(hdrop);
            if !paths.is_empty() {
                (state.on_event)(RemoteWindowEvent::FilesDropped {
                    window_epoch: state.window_epoch,
                    paths,
                });
            }
            LRESULT(0)
        }
        WM_NN_CLOSE_SELF | WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr_val as *mut WindowState));
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
