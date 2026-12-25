//! Windows 原生图形采集管线（Windows Graphics Capture 优先 + DXGI Desktop Duplication 整屏兜底）：
//! - 单窗口与整屏优先走 WGC（`IGraphicsCaptureItemInterop` + `Direct3D11CaptureFramePool::CreateFreeThreaded`），
//!   并关闭视频内光标烘焙（`SetIsCursorCaptureEnabled(false)`）以配合控制端 0ms 本地硬件光标；
//! - 整屏支持 DXGI Desktop Duplication 回退并在 `DXGI_ERROR_ACCESS_LOST` / `DEVICE_REMOVED` 时自动重建；
//! - 采集回调与硬件编码线程之间采用**编码前单槽最新帧合并（Pre-Encode Coalescing）**，
//!   绝不覆盖已编码 P 帧破坏参考链。

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter1, IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, HMONITOR, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows_core::{factory, Interface};

use crate::mf_codec::MfHardwareEncoder;
use crate::types::{EncodedPacket, WinCodecKind};

#[derive(Debug, Clone, Copy)]
pub enum CaptureTarget {
    Window(u64),
    PrimaryDisplay,
}

enum CapturedPixels {
    /// 全 GPU 显存零拷贝直通：WGC/DXGI -> VideoProcessorBlt -> VRAM 3 槽环形 NV12 纹理 -> MFCreateDXGISurfaceBuffer -> 硬件 MFT。
    GpuNv12Surface {
        device: SendCom<ID3D11Device>,
        texture: SendCom<ID3D11Texture2D>,
        coded_w: u32,
        coded_h: u32,
    },
    /// GPU `ID3D11VideoProcessor` 直接转换好的 16px 对齐 NV12（用于软件 MFT 自动兼容回退）。
    GpuNv12(Vec<u8>),
    /// 无 GPU VideoProcessor 时的 BGRA 兜底路径。
    Bgra { stride: u32, data: Vec<u8> },
}

struct RawCapturedFrame {
    width: u32,
    height: u32,
    pts_us: u64,
    pixels: CapturedPixels,
}

/// 编码前单槽最新帧合并队列：编码忙时直接覆盖旧原始帧，零参考链破坏。
struct PreEncodeLatestSlot {
    latest: Mutex<Option<RawCapturedFrame>>,
    cv: Condvar,
    stopped: AtomicBool,
}

impl PreEncodeLatestSlot {
    fn new() -> Self {
        Self {
            latest: Mutex::new(None),
            cv: Condvar::new(),
            stopped: AtomicBool::new(false),
        }
    }

    fn push_latest(&self, frame: RawCapturedFrame) {
        let mut guard = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(frame);
        self.cv.notify_one();
    }

    fn wait_next(&self, timeout: Duration) -> Option<RawCapturedFrame> {
        let mut guard = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = guard.take() {
            return Some(f);
        }
        if self.stopped.load(Ordering::Acquire) {
            return None;
        }
        let (mut guard, _) = self
            .cv
            .wait_timeout(guard, timeout)
            .unwrap_or_else(|e| e.into_inner());
        guard.take()
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.cv.notify_all();
    }
}

/// 单路采集 + Media Foundation 硬件编码管道句柄。
pub struct WinCapturePipeline {
    stop_flag: Arc<AtomicBool>,
    keyframe_flag: Arc<AtomicBool>,
    target_bitrate_bps: Arc<AtomicU32>,
    slot: Arc<PreEncodeLatestSlot>,
    capture_thread: Option<JoinHandle<()>>,
    encode_thread: Option<JoinHandle<()>>,
}

impl WinCapturePipeline {
    pub fn start<F>(
        target: CaptureTarget,
        codec: WinCodecKind,
        fps: u32,
        show_remote_cursor: bool,
        on_packet: F,
    ) -> Result<Self, String>
    where
        F: Fn(EncodedPacket) + Send + Sync + 'static,
    {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let keyframe_flag = Arc::new(AtomicBool::new(true));
        let target_bitrate_bps = Arc::new(AtomicU32::new(0));
        let prefer_gpu_surface = Arc::new(AtomicBool::new(true));
        let slot = Arc::new(PreEncodeLatestSlot::new());
        let cb = Arc::new(on_packet);

        let cap_stop = Arc::clone(&stop_flag);
        let cap_kf = Arc::clone(&keyframe_flag);
        let cap_gpu = Arc::clone(&prefer_gpu_surface);
        let cap_slot = Arc::clone(&slot);
        let capture_thread = thread::Builder::new()
            .name("nn-win-capture".into())
            .spawn(move || {
                run_capture_loop(
                    target,
                    fps,
                    show_remote_cursor,
                    cap_stop,
                    cap_kf,
                    cap_gpu,
                    cap_slot,
                );
            })
            .map_err(|e| format!("启动采集线程失败: {e}"))?;

        let enc_stop = Arc::clone(&stop_flag);
        let enc_kf = Arc::clone(&keyframe_flag);
        let enc_br = Arc::clone(&target_bitrate_bps);
        let enc_gpu = Arc::clone(&prefer_gpu_surface);
        let enc_slot = Arc::clone(&slot);
        let encode_thread = thread::Builder::new()
            .name("nn-win-encode".into())
            .spawn(move || {
                run_encode_loop(codec, fps, enc_stop, enc_kf, enc_br, enc_gpu, enc_slot, cb);
            })
            .map_err(|e| format!("启动编码线程失败: {e}"))?;

        Ok(Self {
            stop_flag,
            keyframe_flag,
            target_bitrate_bps,
            slot,
            capture_thread: Some(capture_thread),
            encode_thread: Some(encode_thread),
        })
    }

    pub fn request_keyframe(&self) {
        self.keyframe_flag.store(true, Ordering::Release);
    }

    pub fn set_bitrate(&self, bitrate_bps: u32) {
        self.target_bitrate_bps
            .store(bitrate_bps.clamp(500_000, 40_000_000), Ordering::Relaxed);
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        self.slot.stop();
        if let Some(t) = self.capture_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.encode_thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for WinCapturePipeline {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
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
        .map_err(|e| format!("D3D11CreateDevice 失败: {e}"))?;
    }
    let dev = device.ok_or_else(|| "D3D11Device 为空".to_string())?;
    let ctx = context.ok_or_else(|| "D3D11DeviceContext 为空".to_string())?;
    if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
        unsafe {
            let _ = mt.SetMultithreadProtected(true);
        }
    }
    Ok((dev, ctx))
}

fn create_winrt_d3d_device(dev: &ID3D11Device) -> Result<IDirect3DDevice, String> {
    let dxgi_dev: IDXGIDevice = dev
        .cast()
        .map_err(|e| format!("QueryInterface IDXGIDevice 失败: {e}"))?;
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_dev) }
        .map_err(|e| format!("CreateDirect3D11DeviceFromDXGIDevice 失败: {e}"))?;
    inspectable
        .cast::<IDirect3DDevice>()
        .map_err(|e| format!("转换为 WinRT IDirect3DDevice 失败: {e}"))
}

fn create_wgc_item(target: CaptureTarget) -> Result<GraphicsCaptureItem, String> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(|e| format!("获取 IGraphicsCaptureItemInterop 失败: {e}"))?;
    unsafe {
        match target {
            CaptureTarget::Window(hwnd_raw) => {
                let hwnd = HWND(hwnd_raw as usize as *mut c_void);
                interop
                    .CreateForWindow::<GraphicsCaptureItem>(hwnd)
                    .map_err(|e| format!("WGC CreateForWindow 失败: {e}"))
            }
            CaptureTarget::PrimaryDisplay => {
                let hmon: HMONITOR = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
                interop
                    .CreateForMonitor::<GraphicsCaptureItem>(hmon)
                    .map_err(|e| format!("WGC CreateForMonitor 失败: {e}"))
            }
        }
    }
}

/// 封装经 MTA 与 `ID3D11Multithread::SetMultithreadProtected(true)` 保护的 COM 对象以便移入 WGC `FreeThreaded` 回调。
struct SendCom<T>(T);
unsafe impl<T> Send for SendCom<T> {}
unsafe impl<T> Sync for SendCom<T> {}

impl<T> From<T> for SendCom<T> {
    fn from(v: T) -> Self {
        Self(v)
    }
}

impl<T> AsRef<T> for SendCom<T> {
    fn as_ref(&self) -> &T {
        &self.0
    }
}

const GPU_NV12_RING_LEN: usize = 3;

struct GpuNv12Resources {
    vpe: SendCom<ID3D11VideoProcessorEnumerator>,
    vp: SendCom<ID3D11VideoProcessor>,
    /// 3 槽 VRAM 环形 NV12 纹理池 + 预缓存 OutputView：
    /// 采集写入槽 i 时，PreEncodeLatestSlot 最多持有一帧、编码线程最多持有一帧，三槽严格无读写竞争。
    nv12_ring: [SendCom<ID3D11Texture2D>; GPU_NV12_RING_LEN],
    out_views: [SendCom<ID3D11VideoProcessorOutputView>; GPU_NV12_RING_LEN],
    ring_idx: usize,
    nv12_staging: Option<SendCom<ID3D11Texture2D>>,
    src_w: u32,
    src_h: u32,
    coded_w: u32,
    coded_h: u32,
}

#[derive(Default)]
struct CaptureReadbackCache {
    gpu_nv12: Option<GpuNv12Resources>,
    bgra_staging: Option<(SendCom<ID3D11Texture2D>, u32, u32)>,
}

type StagingCache = Mutex<CaptureReadbackCache>;

fn align16(v: u32) -> u32 {
    let v = v.max(16);
    (v + 15) & !15
}

/// 采集主循环：优先 WGC（支持独立单窗口和整屏），若整屏 WGC 不可用则自动降级 DXGI Desktop Duplication，
/// 并在 GPU 设备丢失 (`DXGI_ERROR_DEVICE_REMOVED`) 时自动重建恢复。
fn run_capture_loop(
    target: CaptureTarget,
    fps: u32,
    show_remote_cursor: bool,
    stop: Arc<AtomicBool>,
    keyframe_flag: Arc<AtomicBool>,
    prefer_gpu_surface: Arc<AtomicBool>,
    slot: Arc<PreEncodeLatestSlot>,
) {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let start_ts = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        if run_wgc_session(
            target,
            show_remote_cursor,
            start_ts,
            &stop,
            &prefer_gpu_surface,
            &slot,
        )
        .is_ok()
        {
            break;
        }
        if matches!(target, CaptureTarget::PrimaryDisplay) {
            let _ = run_dxgi_duplication_session(
                fps,
                start_ts,
                &stop,
                &keyframe_flag,
                &prefer_gpu_surface,
                &slot,
            );
        }
        // 设备重建退避，防止热循环
        for _ in 0..10 {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

fn run_wgc_session(
    target: CaptureTarget,
    show_remote_cursor: bool,
    start_ts: Instant,
    stop: &Arc<AtomicBool>,
    prefer_gpu_surface: &Arc<AtomicBool>,
    slot: &Arc<PreEncodeLatestSlot>,
) -> Result<(), String> {
    let (dev, ctx) = create_d3d11_device()?;
    let winrt_dev = create_winrt_d3d_device(&dev)?;
    let item = create_wgc_item(target)?;
    let item_size = item
        .Size()
        .map_err(|e| format!("读取 WGC Item Size 失败: {e}"))?;
    if item_size.Width <= 0 || item_size.Height <= 0 {
        return Err("WGC 捕获目标尺寸为 0（可能已最小化或关闭）".into());
    }

    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt_dev,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        item_size,
    )
    .map_err(|e| format!("CreateFreeThreaded FramePool 失败: {e}"))?;

    let session: GraphicsCaptureSession = pool
        .CreateCaptureSession(&item)
        .map_err(|e| format!("CreateCaptureSession 失败: {e}"))?;

    // 按控制端偏好决定是否在视频流内绘制远端系统光标（默认关闭以配合 0ms 本地硬件光标）
    let _ = session.SetIsCursorCaptureEnabled(show_remote_cursor);
    // Win11 下关闭黄色采集边框
    let _ = session.SetIsBorderRequired(false);

    let staging_cache: Arc<StagingCache> = Arc::new(Mutex::new(CaptureReadbackCache::default()));
    let cb_dev = SendCom(dev.clone());
    let cb_ctx = SendCom(ctx.clone());
    let cb_slot = Arc::clone(slot);
    let cb_stop = Arc::clone(stop);
    let cb_gpu = Arc::clone(prefer_gpu_surface);
    let cb_staging = Arc::clone(&staging_cache);
    let cb_winrt_dev = SendCom(winrt_dev.clone());
    let last_size = Arc::new(Mutex::new(item_size));
    let cb_last_size = Arc::clone(&last_size);

    let token = pool
        .FrameArrived(&TypedEventHandler::<
            Direct3D11CaptureFramePool,
            windows_core::IInspectable,
        >::new(move |pool_opt, _| {
            if cb_stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let Some(pool_ref) = pool_opt.as_ref() else {
                return Ok(());
            };
            let Ok(frame) = pool_ref.TryGetNextFrame() else {
                return Ok(());
            };
            let Ok(content_size) = frame.ContentSize() else {
                return Ok(());
            };
            if content_size.Width > 0 && content_size.Height > 0 {
                let mut sz_guard = cb_last_size.lock().unwrap_or_else(|e| e.into_inner());
                if sz_guard.Width != content_size.Width || sz_guard.Height != content_size.Height {
                    let _ = pool_ref.Recreate(
                        cb_winrt_dev.as_ref(),
                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                        2,
                        content_size,
                    );
                    *sz_guard = content_size;
                }
            }
            if let Ok(surface) = frame.Surface() {
                if let Ok(access) = surface.cast::<IDirect3DDxgiInterfaceAccess>() {
                    if let Ok(tex) = unsafe { access.GetInterface::<ID3D11Texture2D>() } {
                        if let Some(raw) = capture_texture_frame(
                            cb_dev.as_ref(),
                            cb_ctx.as_ref(),
                            &tex,
                            &cb_staging,
                            cb_gpu.load(Ordering::Acquire),
                            start_ts.elapsed().as_micros() as u64,
                        ) {
                            cb_slot.push_latest(raw);
                        }
                    }
                }
            }
            Ok(())
        }))
        .map_err(|e| format!("注册 FrameArrived 失败: {e}"))?;

    session
        .StartCapture()
        .map_err(|e| format!("WGC StartCapture 失败: {e}"))?;

    while !stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(50));
    }

    let _ = pool.RemoveFrameArrived(token);
    let _ = session.Close();
    let _ = pool.Close();
    Ok(())
}

/// DXGI Desktop Duplication 整屏回退路径（自动捕获并恢复 `ACCESS_LOST` / `DEVICE_REMOVED`，静止桌面零编码跳帧）。
fn run_dxgi_duplication_session(
    fps: u32,
    start_ts: Instant,
    stop: &Arc<AtomicBool>,
    keyframe_flag: &Arc<AtomicBool>,
    prefer_gpu_surface: &Arc<AtomicBool>,
    slot: &Arc<PreEncodeLatestSlot>,
) -> Result<(), String> {
    let (dev, ctx) = create_d3d11_device()?;
    let dxgi_dev: IDXGIDevice = dev.cast().map_err(|e| format!("IDXGIDevice 失败: {e}"))?;
    let adapter: IDXGIAdapter1 = unsafe { dxgi_dev.GetAdapter() }
        .map_err(|e| format!("GetAdapter 失败: {e}"))?
        .cast()
        .map_err(|e| format!("IDXGIAdapter1 失败: {e}"))?;
    let output = unsafe { adapter.EnumOutputs(0) }
        .map_err(|e| format!("EnumOutputs(0) 失败: {e}"))?;
    let output1: IDXGIOutput1 = output
        .cast()
        .map_err(|e| format!("IDXGIOutput1 失败: {e}"))?;
    let dupl: IDXGIOutputDuplication = unsafe { output1.DuplicateOutput(&dev) }
        .map_err(|e| format!("DuplicateOutput 失败: {e}"))?;

    let staging_cache: StagingCache = Mutex::new(CaptureReadbackCache::default());
    let timeout_ms = (1000 / fps.clamp(15, 120)).max(8);
    let mut has_emitted_first = false;

    while !stop.load(Ordering::Relaxed) {
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        let hr = unsafe { dupl.AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource) };
        match hr {
            Ok(()) => {
                // 静止桌面（仅光标更新且无像素变化、无新 IDR 请求）直接释放跳帧，实现 0% 静止编码开销
                let is_idle_frame = has_emitted_first
                    && frame_info.AccumulatedFrames == 0
                    && frame_info.TotalMetadataBufferSize == 0
                    && !keyframe_flag.load(Ordering::Relaxed);
                if !is_idle_frame {
                    if let Some(res) = resource {
                        if let Ok(tex) = res.cast::<ID3D11Texture2D>() {
                            if let Some(raw) = capture_texture_frame(
                                &dev,
                                &ctx,
                                &tex,
                                &staging_cache,
                                prefer_gpu_surface.load(Ordering::Acquire),
                                start_ts.elapsed().as_micros() as u64,
                            ) {
                                has_emitted_first = true;
                                slot.push_latest(raw);
                            }
                        }
                    }
                }
                let _ = unsafe { dupl.ReleaseFrame() };
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
            Err(e)
                if e.code() == DXGI_ERROR_ACCESS_LOST
                    || e.code() == DXGI_ERROR_DEVICE_REMOVED
                    || e.code() == DXGI_ERROR_DEVICE_RESET =>
            {
                return Err(format!("DXGI Duplication 需要重建: {e}"));
            }
            Err(e) => return Err(format!("AcquireNextFrame 失败: {e}")),
        }
    }
    Ok(())
}

/// 优先通过 D3D11 `ID3D11VideoProcessor` 在 GPU 显存内完成 BGRA -> 16px 对齐 NV12 转换：
/// - `prefer_gpu_surface == true`：直接输出 VRAM 环形 `ID3D11Texture2D` 给硬件 MFT（零 PCIe 回读、零 CPU 像素拷贝）；
/// - `prefer_gpu_surface == false`：回读 1.5 Bpp NV12 供软件 MFT 编码。
fn try_gpu_bgra_to_nv12(
    dev: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    src_tex: &ID3D11Texture2D,
    w: u32,
    h: u32,
    prefer_gpu_surface: bool,
    cache: &mut CaptureReadbackCache,
) -> Option<CapturedPixels> {
    let video_dev: ID3D11VideoDevice = dev.cast().ok()?;
    let video_ctx: ID3D11VideoContext = ctx.cast().ok()?;
    let cw = align16(w);
    let ch = align16(h);

    let need_init = match cache.gpu_nv12.as_ref() {
        Some(r) => r.src_w != w || r.src_h != h || r.coded_w != cw || r.coded_h != ch,
        None => true,
    };
    if need_init {
        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputWidth: w,
            InputHeight: h,
            OutputWidth: cw,
            OutputHeight: ch,
            ..Default::default()
        };
        let vpe = unsafe { video_dev.CreateVideoProcessorEnumerator(&content_desc).ok()? };
        let vp = unsafe { video_dev.CreateVideoProcessor(&vpe, 0).ok()? };
        let gpu_desc = D3D11_TEXTURE2D_DESC {
            Width: cw,
            Height: ch,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut ring_texs: Vec<SendCom<ID3D11Texture2D>> = Vec::with_capacity(GPU_NV12_RING_LEN);
        let mut ring_views: Vec<SendCom<ID3D11VideoProcessorOutputView>> =
            Vec::with_capacity(GPU_NV12_RING_LEN);
        for _ in 0..GPU_NV12_RING_LEN {
            let mut tex = None;
            unsafe { dev.CreateTexture2D(&gpu_desc, None, Some(&mut tex)).ok()? };
            let tex = tex?;
            let mut out_view = None;
            unsafe {
                video_dev
                    .CreateVideoProcessorOutputView(&tex, &vpe, &out_desc, Some(&mut out_view))
                    .ok()?;
            }
            ring_texs.push(SendCom(tex));
            ring_views.push(SendCom(out_view?));
        }

        let nv12_ring: [SendCom<ID3D11Texture2D>; GPU_NV12_RING_LEN] = ring_texs.try_into().ok()?;
        let out_views: [SendCom<ID3D11VideoProcessorOutputView>; GPU_NV12_RING_LEN] =
            ring_views.try_into().ok()?;

        cache.gpu_nv12 = Some(GpuNv12Resources {
            vpe: SendCom(vpe),
            vp: SendCom(vp),
            nv12_ring,
            out_views,
            ring_idx: 0,
            nv12_staging: None,
            src_w: w,
            src_h: h,
            coded_w: cw,
            coded_h: ch,
        });
    }

    let r = cache.gpu_nv12.as_mut()?;
    let slot_idx = r.ring_idx;
    r.ring_idx = (slot_idx + 1) % GPU_NV12_RING_LEN;

    unsafe {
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
        video_dev
            .CreateVideoProcessorInputView(src_tex, r.vpe.as_ref(), &in_desc, Some(&mut in_view))
            .ok()?;

        let streams = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(in_view),
            ..Default::default()
        }];
        let blt_res = video_ctx.VideoProcessorBlt(
            r.vp.as_ref(),
            Some(r.out_views[slot_idx].as_ref()),
            0,
            &streams,
        );
        // 显式释放 ManuallyDrop 包装的 COM InputView，杜绝每帧 GPU 句柄泄漏！
        let [stream] = streams;
        let _ = std::mem::ManuallyDrop::into_inner(stream.pInputSurface);
        blt_res.ok()?;

        if prefer_gpu_surface {
            ctx.Flush();
            return Some(CapturedPixels::GpuNv12Surface {
                device: SendCom(dev.clone()),
                texture: SendCom(r.nv12_ring[slot_idx].as_ref().clone()),
                coded_w: cw,
                coded_h: ch,
            });
        }

        if r.nv12_staging.is_none() {
            let st_desc = D3D11_TEXTURE2D_DESC {
                Width: cw,
                Height: ch,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut nv12_staging = None;
            dev.CreateTexture2D(&st_desc, None, Some(&mut nv12_staging))
                .ok()?;
            r.nv12_staging = Some(SendCom(nv12_staging?));
        }

        let staging = r.nv12_staging.as_ref()?;
        ctx.CopyResource(staging.as_ref(), r.nv12_ring[slot_idx].as_ref());
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(staging.as_ref(), 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .ok()?;

        let cw_u = cw as usize;
        let ch_u = ch as usize;
        let uv_rows = ch_u / 2;
        let pitch = mapped.RowPitch as usize;
        let src_ptr = mapped.pData as *const u8;
        let mut nv12 = vec![0u8; cw_u * (ch_u + uv_rows)];
        for row in 0..(ch_u + uv_rows) {
            ptr::copy_nonoverlapping(
                src_ptr.add(row * pitch),
                nv12.as_mut_ptr().add(row * cw_u),
                cw_u,
            );
        }
        ctx.Unmap(staging.as_ref(), 0);
        Some(CapturedPixels::GpuNv12(nv12))
    }
}

/// 当编码端从 GPU 显存零拷贝路径无缝回落到软件 MFT 时，一次性回读当前 VRAM NV12 纹理，确保连首帧 IDR 也不丢失。
fn readback_nv12_texture_once(
    dev: &ID3D11Device,
    tex: &ID3D11Texture2D,
    coded_w: u32,
    coded_h: u32,
) -> Option<Vec<u8>> {
    let ctx = unsafe { dev.GetImmediateContext().ok()? };
    let st_desc = D3D11_TEXTURE2D_DESC {
        Width: coded_w,
        Height: coded_h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut staging = None;
    unsafe {
        dev.CreateTexture2D(&st_desc, None, Some(&mut staging))
            .ok()?;
    }
    let staging = staging?;
    unsafe {
        ctx.CopyResource(&staging, tex);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .ok()?;
        let cw_u = coded_w as usize;
        let ch_u = coded_h as usize;
        let uv_rows = ch_u / 2;
        let pitch = mapped.RowPitch as usize;
        let src_ptr = mapped.pData as *const u8;
        let mut nv12 = vec![0u8; cw_u * (ch_u + uv_rows)];
        for row in 0..(ch_u + uv_rows) {
            ptr::copy_nonoverlapping(
                src_ptr.add(row * pitch),
                nv12.as_mut_ptr().add(row * cw_u),
                cw_u,
            );
        }
        ctx.Unmap(&staging, 0);
        Some(nv12)
    }
}

fn capture_texture_frame(
    dev: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    src_tex: &ID3D11Texture2D,
    staging_cache: &StagingCache,
    prefer_gpu_surface: bool,
    pts_us: u64,
) -> Option<RawCapturedFrame> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { src_tex.GetDesc(&mut desc) };
    let w = desc.Width;
    let h = desc.Height;
    if w == 0 || h == 0 {
        return None;
    }

    let mut cache = staging_cache.lock().unwrap_or_else(|e| e.into_inner());
    // 1. 优先 GPU 硬件 BGRA -> NV12 转换（硬编环境直出 VRAM 纹理零拷贝；软编环境仅回读 1.5 Bpp NV12）
    if let Some(pixels) =
        try_gpu_bgra_to_nv12(dev, ctx, src_tex, w, h, prefer_gpu_surface, &mut cache)
    {
        return Some(RawCapturedFrame {
            width: w,
            height: h,
            pts_us,
            pixels,
        });
    }

    // 2. 虚拟显卡兜底：BGRA Staging 回读
    let need_recreate = match cache.bgra_staging.as_ref() {
        Some((_, cw, ch)) => *cw != w || *ch != h,
        None => true,
    };
    if need_recreate {
        let mut st_desc = desc;
        st_desc.Usage = D3D11_USAGE_STAGING;
        st_desc.BindFlags = 0;
        st_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        st_desc.MiscFlags = 0;
        let mut st_tex = None;
        unsafe {
            dev.CreateTexture2D(&st_desc, None, Some(&mut st_tex)).ok()?;
        }
        cache.bgra_staging = Some((SendCom(st_tex?), w, h));
    }

    let (st_wrap, _, _) = cache.bgra_staging.as_ref()?;
    let st_tex = st_wrap.as_ref();
    unsafe {
        ctx.CopyResource(st_tex, src_tex);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(st_tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .ok()?;

        let row_bytes = (w as usize) * 4;
        let mut bgra = vec![0u8; row_bytes * (h as usize)];
        let src_ptr = mapped.pData as *const u8;
        let pitch = mapped.RowPitch as usize;
        for row in 0..(h as usize) {
            ptr::copy_nonoverlapping(
                src_ptr.add(row * pitch),
                bgra.as_mut_ptr().add(row * row_bytes),
                row_bytes,
            );
        }
        ctx.Unmap(st_tex, 0);

        Some(RawCapturedFrame {
            width: w,
            height: h,
            pts_us,
            pixels: CapturedPixels::Bgra {
                stride: w * 4,
                data: bgra,
            },
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn run_encode_loop(
    codec: WinCodecKind,
    fps: u32,
    stop: Arc<AtomicBool>,
    keyframe_flag: Arc<AtomicBool>,
    target_bitrate_bps: Arc<AtomicU32>,
    prefer_gpu_surface: Arc<AtomicBool>,
    slot: Arc<PreEncodeLatestSlot>,
    on_packet: Arc<dyn Fn(EncodedPacket) + Send + Sync>,
) {
    let fallback_d3d = create_d3d11_device().ok().map(|(d, _)| d);
    let mut encoder: Option<MfHardwareEncoder> = None;
    let mut applied_bitrate = 0u32;

    while !stop.load(Ordering::Relaxed) {
        let Some(frame) = slot.wait_next(Duration::from_millis(50)) else {
            continue;
        };

        let surface_dev = match &frame.pixels {
            CapturedPixels::GpuNv12Surface { device, .. } => Some(device.as_ref()),
            _ => None,
        };
        let need_rebuild = match encoder.as_ref() {
            Some(enc) => {
                enc.visible_dimensions() != (frame.width, frame.height)
                    || surface_dev.is_some_and(|d| !enc.matches_d3d_device(d))
            }
            None => true,
        };
        if need_rebuild {
            let req = target_bitrate_bps.load(Ordering::Relaxed);
            let bitrate = if req > 0 {
                req
            } else {
                ((frame.width as u64 * frame.height as u64) * 5).clamp(2_000_000, 18_000_000) as u32
            };
            let bind_dev = surface_dev.or(fallback_d3d.as_ref());
            encoder = MfHardwareEncoder::new(
                codec,
                frame.width,
                frame.height,
                fps,
                bitrate,
                bind_dev,
            )
            .ok();
            applied_bitrate = bitrate;
            keyframe_flag.store(true, Ordering::Release);
            if let Some(enc) = encoder.as_ref() {
                if !enc.supports_d3d11_zero_copy() {
                    prefer_gpu_surface.store(false, Ordering::Release);
                }
            }
        }

        let Some(enc) = encoder.as_mut() else {
            continue;
        };
        let req_br = target_bitrate_bps.load(Ordering::Relaxed);
        if req_br > 0 && req_br != applied_bitrate {
            enc.set_bitrate(req_br);
            applied_bitrate = req_br;
        }
        if keyframe_flag.swap(false, Ordering::AcqRel) {
            enc.request_keyframe();
        }

        let enc_res = match &frame.pixels {
            CapturedPixels::GpuNv12Surface {
                device,
                texture,
                coded_w,
                coded_h,
            } => {
                if enc.supports_d3d11_zero_copy() {
                    match enc.encode_d3d11_texture(texture.as_ref(), frame.pts_us) {
                        Ok(pkts) => Ok(pkts),
                        Err(_) => {
                            // 驱动不支持 DXGI Surface 直入时自动无缝降级到 CPU NV12 回读，且当帧不丢！
                            prefer_gpu_surface.store(false, Ordering::Release);
                            if let Some(nv12) = readback_nv12_texture_once(
                                device.as_ref(),
                                texture.as_ref(),
                                *coded_w,
                                *coded_h,
                            ) {
                                enc.encode_nv12(&nv12, frame.pts_us)
                            } else {
                                Ok(Vec::new())
                            }
                        }
                    }
                } else {
                    prefer_gpu_surface.store(false, Ordering::Release);
                    if let Some(nv12) = readback_nv12_texture_once(
                        device.as_ref(),
                        texture.as_ref(),
                        *coded_w,
                        *coded_h,
                    ) {
                        enc.encode_nv12(&nv12, frame.pts_us)
                    } else {
                        Ok(Vec::new())
                    }
                }
            }
            CapturedPixels::GpuNv12(nv12) => enc.encode_nv12(nv12, frame.pts_us),
            CapturedPixels::Bgra { stride, data } => {
                enc.encode_bgra(data, frame.width, frame.height, *stride, frame.pts_us)
            }
        };
        if let Ok(packets) = enc_res {
            for pkt in packets {
                on_packet(pkt);
            }
        }
    }
}
