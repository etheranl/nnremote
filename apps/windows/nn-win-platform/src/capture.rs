//! Windows 原生图形采集管线（Windows Graphics Capture 优先 + DXGI Desktop Duplication 整屏兜底）：
//! - 单窗口与整屏优先走 WGC（`IGraphicsCaptureItemInterop` + `Direct3D11CaptureFramePool::CreateFreeThreaded`），
//!   并关闭视频内光标烘焙（`SetIsCursorCaptureEnabled(false)`）以配合控制端 0ms 本地硬件光标；
//! - 整屏支持 DXGI Desktop Duplication 回退并在 `DXGI_ERROR_ACCESS_LOST` / `DEVICE_REMOVED` 时自动重建；
//! - 采集回调与硬件编码线程之间采用**编码前单槽最新帧合并（Pre-Encode Coalescing）**，
//!   绝不覆盖已编码 P 帧破坏参考链。

use crate::capture_surface::Surface;
use crate::display_hdr;
use crate::encoder_backend::{CpuFrameView, GpuInputFormat, VideoEncoderBackend};
use crate::hdr_shader::{ConvertPathMode, HdrConvertMode, HdrShaderPipeline, OutputSlotViews};
use crate::pacing::{next_pts, Cadence, WATCHDOG};
use crate::video_wake::{EncoderWake, Event};
use nn_video_trace::{record, Stage};
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Foundation::{TimeSpan, TypedEventHandler};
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
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEX2D_VPIV,
    D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter1, IDXGIDevice, IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, HMONITOR, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows_core::{factory, Interface};

use crate::encoder_stream::KeyframeWait;
use crate::mf_codec::{ComApartment, MfHardwareEncoder};
use crate::types::{EncodedPacket, WinCodecKind, WinColorSpace};

#[derive(Debug, Clone, Copy)]
pub enum CaptureTarget {
    Window { hwnd: u64, pid: u32 },
    PrimaryDisplay,
}

enum CapturedPixels {
    /// Private BGRA texture. WGC and duplication never relinquish their own buffer to the encoder.
    BgraSurface(Arc<Surface>),
    /// Private GPU surface already converted into the exact `GpuInputFormat` expected by the encoder backend.
    GpuEncodedSurface {
        surface: Arc<Surface>,
        format: GpuInputFormat,
    },
    GpuNv12(Vec<u8>),
    Bgra {
        stride: u32,
        data: Vec<u8>,
    },
}

struct RawCapturedFrame {
    pending_since: Instant,
    generation: u64,
    input_id: u64,
    width: u32,
    height: u32,
    pts_us: u64,
    pixels: CapturedPixels,
}

type Lost = Arc<dyn Fn(u64) + Send + Sync>;
type Publish = Arc<dyn Fn(EncodedPacket) + Send + Sync>;

struct PreEncodeLatestSlot {
    stream: u64,
    origin: Instant,
    inputs: AtomicU64,
    generation: AtomicU64,
    latest: Mutex<Option<RawCapturedFrame>>,
    stopped: AtomicBool,
    keyframe: AtomicBool,
    bitrate: AtomicU32,
    wake: Arc<EncoderWake>,
    capture_wake: Event,
    on_lost: Lost,
}

impl PreEncodeLatestSlot {
    fn new(stream: u64, bitrate: u32, on_lost: Lost) -> Result<Self, String> {
        Ok(Self {
            stream,
            origin: Instant::now(),
            inputs: AtomicU64::new(0),
            generation: AtomicU64::new(1),
            latest: Mutex::new(None),
            stopped: AtomicBool::new(false),
            keyframe: AtomicBool::new(true),
            bitrate: AtomicU32::new(bitrate),
            wake: Arc::new(EncoderWake::new()?),
            capture_wake: Event::new()?,
            on_lost,
        })
    }
    fn now_us(&self) -> u64 {
        self.origin.elapsed().as_micros() as u64
    }
    fn current(&self, generation: u64) -> bool {
        !self.stopped.load(Ordering::Acquire)
            && self.generation.load(Ordering::Acquire) == generation
    }

    fn push_latest(&self, mut frame: RawCapturedFrame) {
        let old = {
            let mut latest = self.latest.lock().unwrap();
            if !self.current(frame.generation)
                || latest
                    .as_ref()
                    .is_some_and(|old| old.input_id >= frame.input_id)
            {
                return;
            }
            if let Some(old) = latest
                .as_ref()
                .filter(|old| old.generation == frame.generation)
            {
                frame.pending_since = old.pending_since;
            }
            latest.replace(frame)
        };
        if let Some(old) = old {
            record(
                Stage::Merged,
                self.stream,
                old.generation,
                old.input_id,
                old.pts_us,
                0,
            );
        }
        self.wake.signal();
    }

    fn invalidate(&self, generation: u64) {
        if self
            .generation
            .compare_exchange(
                generation,
                generation + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return;
        }
        let stale = self
            .latest
            .lock()
            .unwrap()
            .take_if(|frame| frame.generation <= generation);
        drop(stale);
        record(
            Stage::Invalidate,
            self.stream,
            generation,
            0,
            self.now_us(),
            0,
        );
        self.wake.signal();
        (self.on_lost)(generation + 1);
    }

    fn request_keyframe(&self) {
        self.keyframe.store(true, Ordering::Release);
        self.wake.signal();
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.wake.signal();
        self.capture_wake.signal();
    }
}

/// 单路采集 + Media Foundation 硬件编码管道句柄。
pub struct WinCapturePipeline {
    slot: Arc<PreEncodeLatestSlot>,
    capture_thread: Option<JoinHandle<()>>,
    encode_thread: Option<JoinHandle<()>>,
}

pub struct CaptureOptions {
    pub target: CaptureTarget,
    pub stream: u64,
    pub codec: WinCodecKind,
    pub color_space: WinColorSpace,
    pub fps: u32,
    pub show_remote_cursor: bool,
    pub bitrate_bps: u32,
    pub peak_bitrate_bps: u32,
}

impl WinCapturePipeline {
    pub fn start<F>(options: CaptureOptions, on_lost: Lost, on_packet: F) -> Result<Self, String>
    where
        F: Fn(EncodedPacket) + Send + Sync + 'static,
    {
        let CaptureOptions {
            target,
            stream,
            codec,
            color_space,
            fps,
            show_remote_cursor,
            bitrate_bps,
            peak_bitrate_bps,
        } = options;
        let slot = Arc::new(PreEncodeLatestSlot::new(stream, bitrate_bps, on_lost)?);
        let cap = slot.clone();
        let capture_thread = thread::Builder::new()
            .name("nn-win-capture".into())
            .spawn(move || {
                run_capture_loop(target, codec, color_space, show_remote_cursor, &cap)
            })
            .map_err(|e| format!("启动采集线程失败: {e}"))?;
        let enc = slot.clone();
        let encode_thread = match thread::Builder::new()
            .name("nn-win-encode".into())
            .spawn(move || {
                run_encode_loop(
                    codec,
                    color_space,
                    fps,
                    peak_bitrate_bps,
                    &enc,
                    Arc::new(on_packet),
                )
            }) {
            Ok(thread) => thread,
            Err(e) => {
                slot.stop();
                let _ = capture_thread.join();
                return Err(format!("启动编码线程失败: {e}"));
            }
        };
        Ok(Self {
            slot,
            capture_thread: Some(capture_thread),
            encode_thread: Some(encode_thread),
        })
    }

    pub fn request_keyframe(&self) {
        self.slot.request_keyframe();
    }
    pub fn set_bitrate(&self, bitrate_bps: u32) {
        self.slot
            .bitrate
            .store(bitrate_bps.clamp(500_000, 500_000_000), Ordering::Release);
        self.slot.wake.signal();
    }
    pub fn request_stop(&self) {
        self.slot.stop();
    }

    pub fn stop(&mut self) {
        self.request_stop();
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

/// High-refresh modes require high-resolution waitable timers; fall back to 60 fps otherwise.
pub fn capture_fps_limit() -> u32 {
    if EncoderWake::new().is_ok_and(|wake| wake.high_resolution) {
        144
    } else {
        60
    }
}

pub fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let feature_levels = [D3D_FEATURE_LEVEL_11_0];
    let mut device = None;
    let mut context = None;
    unsafe {
        let mut create = |flags| {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                flags,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        // 不支持 VideoProcessor 的适配器仍可用 BGRA 采集和软件编码。
        create(D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT)
            .or_else(|_| create(D3D11_CREATE_DEVICE_BGRA_SUPPORT))
            .map_err(|e| format!("D3D11CreateDevice 失败: {e}"))?;
    }
    let dev = device.ok_or_else(|| "D3D11Device 为空".to_string())?;
    let ctx = context.ok_or_else(|| "D3D11DeviceContext 为空".to_string())?;
    let mt = ctx
        .cast::<ID3D11Multithread>()
        .or_else(|_| dev.cast::<ID3D11Multithread>())
        .map_err(|e| format!("D3D11 多线程保护不可用: {e}"))?;
    unsafe {
        let _ = mt.SetMultithreadProtected(true);
        if !mt.GetMultithreadProtected().as_bool() {
            return Err("无法保护 D3D11 共享设备".into());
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
            CaptureTarget::Window {
                hwnd: hwnd_raw,
                pid,
            } => {
                if !crate::window_catalog::matches_capture_window(hwnd_raw, pid) {
                    return Err("窗口不可用".into());
                }
                let hwnd = HWND(hwnd_raw as usize as *mut c_void);
                interop
                    .CreateForWindow::<GraphicsCaptureItem>(hwnd)
                    .map_err(|e| format!("WGC CreateForWindow 失败: {e}"))
            }
            CaptureTarget::PrimaryDisplay => {
                let hmon: HMONITOR =
                    MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
                interop
                    .CreateForMonitor::<GraphicsCaptureItem>(hmon)
                    .map_err(|e| format!("WGC CreateForMonitor 失败: {e}"))
            }
        }
    }
}

// 8 NV12 slots cover 4 in-flight MFT surfaces + 1 latest slot + 1 retained static frame +
// 2 capture headroom slots for 144 Hz zero-copy capture.
const GPU_NV12_RING_LEN: usize = 8;
const BGRA_SLOTS: usize = 3;

struct GpuNv12Pool {
    video_dev: ID3D11VideoDevice,
    video_ctx: ID3D11VideoContext,
    vpe: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    nv12_ring: Vec<Arc<Surface>>,
    out_views: Vec<ID3D11VideoProcessorOutputView>,
    src_w: u32,
    src_h: u32,
    coded_w: u32,
    coded_h: u32,
}

struct GpuShaderPool {
    pipeline: HdrShaderPipeline,
    mode: HdrConvertMode,
    path: ConvertPathMode,
    bind_flags: u32,
    ring: Vec<Arc<Surface>>,
    views: Vec<OutputSlotViews>,
    src_w: u32,
    src_h: u32,
    coded_w: u32,
    coded_h: u32,
}

struct CaptureSurfacePool {
    target_format: GpuInputFormat,
    nv12: Option<GpuNv12Pool>,
    nv12_unsupported: bool,
    shader: Option<GpuShaderPool>,
    bgra: BgraPool,
}

#[derive(Default)]
struct CaptureReadbackCache {
    nv12_staging: Option<(Arc<Surface>, u32, u32)>,
    bgra_staging: Option<(Arc<Surface>, u32, u32)>,
}

impl CaptureSurfacePool {
    fn new(target_format: GpuInputFormat) -> Self {
        Self {
            target_format,
            nv12: None,
            nv12_unsupported: false,
            shader: None,
            bgra: BgraPool::default(),
        }
    }

    fn has_free_slot(&self) -> bool {
        if let Some(pool) = &self.shader {
            return pool.ring.iter().any(|t| Arc::strong_count(t) == 1)
                || pool.ring.len() < GPU_NV12_RING_LEN;
        }
        if self.target_format == GpuInputFormat::Bgra8 || self.nv12_unsupported {
            return self.bgra.reserve(if self.target_format == GpuInputFormat::Bgra8 {
                GPU_NV12_RING_LEN
            } else {
                BGRA_SLOTS
            })
            .is_some();
        }
        match &self.nv12 {
            Some(pool) => {
                pool.nv12_ring.iter().any(|t| Arc::strong_count(t) == 1)
                    || pool.nv12_ring.len() < GPU_NV12_RING_LEN
            }
            None => true,
        }
    }

    fn capture(
        &mut self,
        dev: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        expected: Option<(u32, u32)>,
        sdr_white_nits: f32,
    ) -> Result<CapturedPixels, String> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            src.GetDesc(&mut desc);
        }
        let valid_src = desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM
            || desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
        if desc.Width == 0
            || desc.Height == 0
            || desc.ArraySize != 1
            || desc.SampleDesc.Count != 1
            || desc.MipLevels != 1
            || !valid_src
            || expected.is_some_and(|size| size != (desc.Width, desc.Height))
        {
            return Err("采集纹理与目标尺寸或格式不符".into());
        }

        if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            let mode = match self.target_format {
                GpuInputFormat::P010 => HdrConvertMode::ScrgbToP010,
                GpuInputFormat::Y410 => HdrConvertMode::ScrgbToY410,
                GpuInputFormat::Abgr10 => HdrConvertMode::ScrgbToAbgr10PqRgb { swap_rb: false },
                GpuInputFormat::Nv12 => HdrConvertMode::ScrgbToSdrNv12,
                GpuInputFormat::Ayuv => HdrConvertMode::ScrgbToSdrAyuv,
                GpuInputFormat::Bgra8 => {
                    return Err("HDR scRGB 源不支持直接拷贝至 BGRA8 编码槽".into())
                }
            };
            let surface = self.convert_with_shader(
                dev,
                ctx,
                src,
                desc.Width,
                desc.Height,
                sdr_white_nits,
                mode,
            )?;
            return Ok(CapturedPixels::GpuEncodedSurface {
                surface,
                format: self.target_format,
            });
        }

        // BGRA8 源（SDR 显示器）
        match self.target_format {
            GpuInputFormat::P010 | GpuInputFormat::Y410 | GpuInputFormat::Abgr10 => {
                Err("HDR10 10-bit 编码要求显示器处于 HDR scRGB (RGBA16F) 模式".into())
            }
            GpuInputFormat::Ayuv => {
                let surface = self.convert_with_shader(
                    dev,
                    ctx,
                    src,
                    desc.Width,
                    desc.Height,
                    sdr_white_nits,
                    HdrConvertMode::BgraToAyuv,
                )?;
                Ok(CapturedPixels::GpuEncodedSurface {
                    surface,
                    format: GpuInputFormat::Ayuv,
                })
            }
            GpuInputFormat::Bgra8 => {
                let idx = self
                    .bgra
                    .reserve(GPU_NV12_RING_LEN)
                    .ok_or("采集 BGRA8 纹理槽已满")?;
                let surface = self.bgra.copy(idx, ctx, src, expected)?;
                Ok(CapturedPixels::GpuEncodedSurface {
                    surface,
                    format: GpuInputFormat::Bgra8,
                })
            }
            GpuInputFormat::Nv12 => {
                if !self.nv12_unsupported {
                    match self.try_blit_nv12(dev, ctx, src, desc.Width, desc.Height) {
                        Ok(Some(surface)) => {
                            return Ok(CapturedPixels::GpuEncodedSurface {
                                surface,
                                format: GpuInputFormat::Nv12,
                            })
                        }
                        Ok(None) => self.nv12_unsupported = true,
                        Err(e) => return Err(e),
                    }
                }
                let idx = self.bgra.reserve(BGRA_SLOTS).ok_or("采集纹理槽已满")?;
                let surface = self.bgra.copy(idx, ctx, src, expected)?;
                Ok(CapturedPixels::BgraSurface(surface))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn convert_with_shader(
        &mut self,
        dev: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        w: u32,
        h: u32,
        sdr_white_nits: f32,
        mode: HdrConvertMode,
    ) -> Result<Arc<Surface>, String> {
        let cw = align16(w);
        let ch = align16(h);
        if let Some(pool) = &self.shader {
            if pool.mode != mode
                || pool.src_w != w
                || pool.src_h != h
                || pool.coded_w != cw
                || pool.coded_h != ch
            {
                return Err("采集尺寸或色彩转换模式变化".into());
            }
        } else {
            let pipeline = HdrShaderPipeline::new(dev)?;
            let (path, bind_flags) = HdrShaderPipeline::choose_path_and_bind_flags(dev, mode)?;
            self.shader = Some(GpuShaderPool {
                pipeline,
                mode,
                path,
                bind_flags,
                ring: Vec::with_capacity(GPU_NV12_RING_LEN),
                views: Vec::with_capacity(GPU_NV12_RING_LEN),
                src_w: w,
                src_h: h,
                coded_w: cw,
                coded_h: ch,
            });
        }
        let pool = self.shader.as_mut().unwrap();
        let slot_idx = match pool.ring.iter().position(|t| Arc::strong_count(t) == 1) {
            Some(idx) => idx,
            None if pool.ring.len() < GPU_NV12_RING_LEN => {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: cw,
                    Height: ch,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: mode.dst_format(),
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: pool.bind_flags,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let surface = Surface::allocate(dev, &desc)?;
                let views = HdrShaderPipeline::create_output_views(
                    dev,
                    &surface.texture,
                    mode,
                    pool.path,
                )?;
                let idx = pool.ring.len();
                pool.ring.push(surface);
                pool.views.push(views);
                idx
            }
            None => return Err("采集色彩转换纹理槽已满".into()),
        };
        pool.pipeline.convert(
            dev,
            ctx,
            src,
            w,
            h,
            cw,
            ch,
            sdr_white_nits,
            mode,
            &pool.views[slot_idx],
        )?;
        pool.ring[slot_idx].mark_gpu_work(ctx);
        unsafe {
            ctx.Flush();
            dev.GetDeviceRemovedReason()
                .map_err(|e| format!("GPU 设备已移除: {e}"))?;
        }
        Ok(pool.ring[slot_idx].clone())
    }

    fn try_blit_nv12(
        &mut self,
        dev: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        w: u32,
        h: u32,
    ) -> Result<Option<Arc<Surface>>, String> {
        let cw = align16(w);
        let ch = align16(h);
        if let Some(pool) = &self.nv12 {
            if pool.src_w != w || pool.src_h != h || pool.coded_w != cw || pool.coded_h != ch {
                return Err("采集尺寸变化".into());
            }
        } else {
            let Ok(video_dev) = dev.cast::<ID3D11VideoDevice>() else {
                return Ok(None);
            };
            let Ok(video_ctx) = ctx.cast::<ID3D11VideoContext>() else {
                return Ok(None);
            };
            let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputWidth: w,
                InputHeight: h,
                OutputWidth: cw,
                OutputHeight: ch,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
                ..Default::default()
            };
            let Ok(vpe) = (unsafe { video_dev.CreateVideoProcessorEnumerator(&content_desc) })
            else {
                return Ok(None);
            };
            let Ok(vp) = (unsafe { video_dev.CreateVideoProcessor(&vpe, 0) }) else {
                return Ok(None);
            };
            unsafe {
                video_ctx.VideoProcessorSetStreamFrameFormat(
                    &vp,
                    0,
                    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                );
                // Disable driver auto-enhancement / denoise / deinterlace shaders for minimal 4K latency.
                video_ctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            }
            self.nv12 = Some(GpuNv12Pool {
                video_dev,
                video_ctx,
                vpe,
                vp,
                nv12_ring: Vec::with_capacity(GPU_NV12_RING_LEN),
                out_views: Vec::with_capacity(GPU_NV12_RING_LEN),
                src_w: w,
                src_h: h,
                coded_w: cw,
                coded_h: ch,
            });
        }

        let pool = self.nv12.as_mut().unwrap();
        let slot_idx = match pool
            .nv12_ring
            .iter()
            .position(|t| Arc::strong_count(t) == 1)
        {
            Some(idx) => idx,
            None if pool.nv12_ring.len() < GPU_NV12_RING_LEN => {
                let gpu_desc = D3D11_TEXTURE2D_DESC {
                    Width: cw,
                    Height: ch,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_NV12,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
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
                let tex = Surface::allocate(dev, &gpu_desc)?;
                let mut out_view = None;
                let res = unsafe {
                    pool.video_dev.CreateVideoProcessorOutputView(
                        &tex.texture,
                        &pool.vpe,
                        &out_desc,
                        Some(&mut out_view),
                    )
                };
                if res.is_err() {
                    return Ok(None);
                }
                let Some(out_view) = out_view else {
                    return Ok(None);
                };
                let idx = pool.nv12_ring.len();
                pool.nv12_ring.push(tex);
                pool.out_views.push(out_view);
                idx
            }
            None => return Err("采集 NV12 纹理槽已满".into()),
        };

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
            if pool
                .video_dev
                .CreateVideoProcessorInputView(src, &pool.vpe, &in_desc, Some(&mut in_view))
                .is_err()
            {
                return Ok(None);
            }
            let streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(in_view),
                ..Default::default()
            }];
            let blt_res = pool.video_ctx.VideoProcessorBlt(
                &pool.vp,
                Some(&pool.out_views[slot_idx]),
                0,
                &streams,
            );
            let [stream] = streams;
            let _ = std::mem::ManuallyDrop::into_inner(stream.pInputSurface);
            if blt_res.is_err() {
                dev.GetDeviceRemovedReason()
                    .map_err(|e| format!("GPU 设备已移除: {e}"))?;
                return Ok(None);
            }
            pool.nv12_ring[slot_idx].mark_gpu_work(ctx);
            ctx.Flush();
            dev.GetDeviceRemovedReason()
                .map_err(|e| format!("GPU 设备已移除: {e}"))?;
        }
        Ok(Some(pool.nv12_ring[slot_idx].clone()))
    }
}

fn align16(v: u32) -> u32 {
    (v.max(16) + 15) & !15
}

/// Only the capture thread ever adds owners from this pool.
#[derive(Default)]
struct BgraPool(Vec<Arc<Surface>>);

impl BgraPool {
    fn reserve(&self, max_slots: usize) -> Option<usize> {
        self.0
            .iter()
            .position(|t| Arc::strong_count(t) == 1)
            .or_else(|| (self.0.len() < max_slots).then_some(self.0.len()))
    }
    fn copy(
        &mut self,
        idx: usize,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        expected: Option<(u32, u32)>,
    ) -> Result<Arc<Surface>, String> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            src.GetDesc(&mut desc);
        }
        if desc.Width == 0
            || desc.Height == 0
            || desc.ArraySize != 1
            || desc.SampleDesc.Count != 1
            || desc.MipLevels != 1
            || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
            || expected.is_some_and(|size| size != (desc.Width, desc.Height))
        {
            return Err("采集纹理与目标尺寸或格式不符".into());
        }
        if idx == self.0.len() {
            desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
            desc.MiscFlags = 0;
            desc.CPUAccessFlags = 0;
            desc.Usage = D3D11_USAGE_DEFAULT;
            let dev = unsafe { ctx.GetDevice() }.map_err(|e| format!("采集设备失效: {e}"))?;
            self.0.push(Surface::allocate(&dev, &desc)?);
        }
        let surface = &self.0[idx];
        let mut own = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            surface.texture.GetDesc(&mut own);
        }
        if own.Width != desc.Width || own.Height != desc.Height || own.Format != desc.Format {
            return Err("采集尺寸变化".into());
        }
        unsafe {
            ctx.CopyResource(&surface.texture, src);
            // Flush immediately into the WDDM queue so CopyResource is ordered before
            // the WGC/DXGI frame is released, without blocking CPU on a full GPU drain.
            // Subsequent VideoProcessorBlt and CopyResource calls share this immediate
            // context, so D3D11 strictly serializes reads before slot reuse.
            ctx.Flush();
            surface
                .device()
                .GetDeviceRemovedReason()
                .map_err(|e| format!("GPU 设备已移除: {e}"))?;
        }
        Ok(surface.clone())
    }
}

impl CaptureTarget {
    fn valid(self) -> bool {
        match self {
            Self::Window { hwnd, pid } => crate::window_catalog::matches_capture_window(hwnd, pid),
            Self::PrimaryDisplay => true,
        }
    }
}

fn select_target_gpu_format(codec: WinCodecKind, color_space: WinColorSpace) -> GpuInputFormat {
    // RD-057: NVIDIA GPU 的 10-bit 4:4:4 HDR10 选用前置 PQ RGB (`Abgr10`)，Intel GPU 选用 `Y410`；
    // 8-bit 4:4:4 统一使用 `Ayuv`（兼容 SDR BGRA 与 HDR scRGB 源），4:2:0 使用 `Nv12`/`P010`。
    let prefer_nvenc_rgb =
        matches!(codec, WinCodecKind::Hevc10Bit444) && crate::nvenc_codec::default_adapter_is_nvidia();
    GpuInputFormat::for_codec(codec, color_space, prefer_nvenc_rgb)
}

fn run_capture_loop(
    target: CaptureTarget,
    codec: WinCodecKind,
    color_space: WinColorSpace,
    cursor: bool,
    slot: &Arc<PreEncodeLatestSlot>,
) {
    if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_err() {
        slot.invalidate(1);
        slot.stop();
        return;
    }
    let target_format = select_target_gpu_format(codec, color_space);
    while !slot.stopped.load(Ordering::Acquire) {
        let generation = slot.generation.load(Ordering::Acquire);
        if !target.valid() {
            slot.capture_wake.wait_ms(150);
            continue;
        }
        let closed = Arc::new(AtomicBool::new(false));
        let result = run_wgc_session(
            target,
            target_format,
            color_space,
            cursor,
            slot,
            generation,
            closed.clone(),
        );
        if result.is_ok() || slot.stopped.load(Ordering::Acquire) {
            break;
        }
        slot.invalidate(generation);
        if closed.load(Ordering::Acquire) && matches!(target, CaptureTarget::Window { .. }) {
            // Do not bind even a recycled HWND in the same process after Item.Closed.
            slot.stop();
            break;
        }
        if matches!(target, CaptureTarget::PrimaryDisplay) && !cursor {
            let generation = slot.generation.load(Ordering::Acquire);
            if run_dxgi_duplication_session(target_format, color_space, slot, generation).is_ok() {
                break;
            }
            slot.invalidate(generation);
        }
        slot.capture_wake.wait_ms(120);
    }
    unsafe {
        RoUninitialize();
    }
}

fn run_wgc_session(
    target: CaptureTarget,
    target_format: GpuInputFormat,
    color_space: WinColorSpace,
    show_remote_cursor: bool,
    slot: &Arc<PreEncodeLatestSlot>,
    generation: u64,
    closed: Arc<AtomicBool>,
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

    let hwnd_opt = match target {
        CaptureTarget::Window { hwnd, .. } => Some(hwnd),
        CaptureTarget::PrimaryDisplay => None,
    };
    let mut hdr_state = display_hdr::query_target_hdr_state(hwnd_opt);
    // 源采集格式由显示器系统 HDR 决定（§5.2）：即便当前会话为默认 SDR，HDR 屏仍以 RGBA16F 采集再由 Host 色调映射
    let use_fp16 = hdr_state.hdr_active || color_space == WinColorSpace::Hdr10PqBt2020;
    let pool_format = if use_fp16 {
        DirectXPixelFormat::R16G16B16A16Float
    } else {
        DirectXPixelFormat::B8G8R8A8UIntNormalized
    };

    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt_dev, pool_format, 3, item_size)
        .map_err(|e| format!("CreateFreeThreaded FramePool 失败: {e}"))?;

    let session: GraphicsCaptureSession = pool
        .CreateCaptureSession(&item)
        .map_err(|e| format!("CreateCaptureSession 失败: {e}"))?;

    if session
        .SetIsCursorCaptureEnabled(show_remote_cursor)
        .is_err()
        && session.IsCursorCaptureEnabled().ok() != Some(show_remote_cursor)
    {
        return Err("无法按订阅设置系统光标".into());
    }
    let _ = session.SetIsBorderRequired(false);
    // Unlock high-refresh WGC capture (1 ms minimum update interval) on supported
    // Windows 11 builds so 144 Hz / 165 Hz displays are not throttled to 48 / 55 fps
    // by WGC's default ~16.67 ms interval. Older Windows versions return E_NOINTERFACE
    // and safely continue with system default.
    let prev_interval_us = session
        .MinUpdateInterval()
        .ok()
        .map(|t| (t.Duration.max(0) as u64) / 10)
        .unwrap_or(0);
    let set_ok = session
        .SetMinUpdateInterval(TimeSpan { Duration: 10_000 })
        .is_ok();
    let cur_interval_us = session
        .MinUpdateInterval()
        .ok()
        .map(|t| (t.Duration.max(0) as u64) / 10)
        .unwrap_or(0);
    record(
        Stage::HighRefresh,
        slot.stream,
        generation,
        u64::from(set_ok),
        prev_interval_us,
        cur_interval_us,
    );

    // Callbacks only signal. Reads, timestamps, size checks and copies all have one owner.
    let pending = Arc::new(AtomicBool::new(false));
    let notified = pending.clone();
    let listener = Arc::downgrade(slot);
    let token = pool
        .FrameArrived(&TypedEventHandler::<
            Direct3D11CaptureFramePool,
            windows_core::IInspectable,
        >::new(move |_, _| {
            if let Some(slot) = listener.upgrade().filter(|s| s.current(generation)) {
                notified.store(true, Ordering::Release);
                slot.capture_wake.signal();
            }
            Ok(())
        }))
        .map_err(|e| format!("注册 FrameArrived 失败: {e}"))?;
    let listener = Arc::downgrade(slot);
    let ended = closed.clone();
    let close_token = item
        .Closed(&TypedEventHandler::<
            GraphicsCaptureItem,
            windows_core::IInspectable,
        >::new(move |_, _| {
            ended.store(true, Ordering::Release);
            if let Some(slot) = listener.upgrade().filter(|s| s.current(generation)) {
                slot.invalidate(generation);
                slot.capture_wake.signal();
            }
            Ok(())
        }))
        .map_err(|e| format!("注册 WGC Closed 失败: {e}"))?;

    let result = (|| {
        session
            .StartCapture()
            .map_err(|e| format!("WGC StartCapture 失败: {e}"))?;
        let started = Instant::now();
        let mut last_hdr_poll = Instant::now();
        let mut owned = CaptureSurfacePool::new(target_format);
        let mut first = false;
        let mut last_time = None;
        let mut blocked_since = None;
        while slot.current(generation) {
            if !target.valid() || closed.load(Ordering::Acquire) {
                return Err("目标窗口失效".into());
            }
            if last_hdr_poll.elapsed() >= Duration::from_millis(500) {
                last_hdr_poll = Instant::now();
                let next_hdr = display_hdr::query_target_hdr_state(hwnd_opt);
                let next_fp16 =
                    next_hdr.hdr_active || color_space == WinColorSpace::Hdr10PqBt2020;
                if next_fp16 != use_fp16 {
                    return Err("目标显示器 HDR 状态变化，重建 WGC 采集池".into());
                }
                hdr_state = next_hdr;
            }
            unsafe { dev.GetDeviceRemovedReason() }.map_err(|e| format!("采集设备失效: {e}"))?;
            if !first && started.elapsed() >= Duration::from_secs(2) {
                return Err("WGC 等待首帧超时".into());
            }
            if !pending.load(Ordering::Acquire) && blocked_since.is_none() {
                slot.capture_wake.wait_ms(120);
                continue;
            }
            if blocked_since.is_some_and(|t: Instant| t.elapsed() >= Duration::from_millis(350)) {
                return Err("等待尾帧超时，重新采集原目标".into());
            }
            if !owned.has_free_slot() {
                blocked_since.get_or_insert_with(Instant::now);
                slot.capture_wake.wait_ms(16);
                continue;
            }
            let mut copied = false;
            pending.store(false, Ordering::Release);
            // Drain WGC's 3-slot pool and keep only the newest valid frame so we never
            // waste a 4K GPU conversion on a frame that is already superseded.
            let mut newest_frame = None;
            for _ in 0..3 {
                match pool.TryGetNextFrame() {
                    Ok(frame) => {
                        if let Some(old) = newest_frame.replace(frame) {
                            let _ = old.Close();
                        }
                    }
                    Err(e)
                        if e.code().is_ok()
                            || e.code() == windows::Win32::Foundation::E_POINTER =>
                    {
                        break;
                    }
                    Err(e) => {
                        if let Some(old) = newest_frame.take() {
                            let _ = old.Close();
                        }
                        return Err(format!("WGC 取帧失败: {e}"));
                    }
                }
            }
            if let Some(frame) = newest_frame {
                let size = frame
                    .ContentSize()
                    .map_err(|e| format!("读取窗口尺寸失败: {e}"))?;
                if size != item_size {
                    let _ = frame.Close();
                    return Err("WGC 窗口尺寸变化".into());
                }
                let pts = slot.now_us();
                let system_time = frame.SystemRelativeTime().ok().map(|t| t.Duration);
                if matches!((last_time,system_time),(Some(prev),Some(now)) if now<prev) {
                    let _ = frame.Close();
                    continue;
                }
                let input_id = slot.inputs.fetch_add(1, Ordering::Relaxed) + 1;
                record(
                    Stage::Wgc,
                    slot.stream,
                    generation,
                    input_id,
                    pts,
                    system_time.unwrap_or(0).max(0) as u64 / 10,
                );
                let access = frame
                    .Surface()
                    .and_then(|s| s.cast::<IDirect3DDxgiInterfaceAccess>())
                    .map_err(|e| format!("读取 WGC 表面失败: {e}"))?;
                let tex = unsafe { access.GetInterface::<ID3D11Texture2D>() }
                    .map_err(|e| format!("读取 WGC 纹理失败: {e}"))?;
                let (width, height) = (size.Width as u32, size.Height as u32);
                let pixels = owned.capture(
                    &dev,
                    &ctx,
                    &tex,
                    Some((width, height)),
                    f32::from(hdr_state.sdr_white_nits),
                )?;
                drop(tex);
                drop(access);
                let _ = frame.Close();
                if !target.valid() || closed.load(Ordering::Acquire) {
                    return Err("窗口已不可见".into());
                }
                last_time = system_time.or(last_time);
                slot.push_latest(RawCapturedFrame {
                    pending_since: Instant::now(),
                    generation,
                    input_id,
                    width,
                    height,
                    pts_us: pts,
                    pixels,
                });
                first = true;
                copied = true;
                blocked_since = None;
            }
            if !copied && blocked_since.is_some() {
                slot.capture_wake.wait_ms(16);
            }
        }
        if closed.load(Ordering::Acquire) {
            Err("WGC 目标已关闭".into())
        } else {
            Ok(())
        }
    })();
    if result.is_err() {
        slot.invalidate(generation);
    }
    let _ = item.RemoveClosed(close_token);
    let _ = pool.RemoveFrameArrived(token);
    let _ = session.Close();
    let _ = pool.Close();
    result
}

/// Never assume adapter output zero is the display selected by the viewer.
fn run_dxgi_duplication_session(
    target_format: GpuInputFormat,
    color_space: WinColorSpace,
    slot: &PreEncodeLatestSlot,
    generation: u64,
) -> Result<(), String> {
    let (dev, ctx) = create_d3d11_device()?;
    let dxgi_dev: IDXGIDevice = dev.cast().map_err(|e| format!("IDXGIDevice 失败: {e}"))?;
    let adapter: IDXGIAdapter1 = unsafe { dxgi_dev.GetAdapter() }
        .map_err(|e| format!("GetAdapter 失败: {e}"))?
        .cast()
        .map_err(|e| format!("IDXGIAdapter1 失败: {e}"))?;
    let monitor = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    let output = (0..32)
        .map_while(|i| unsafe { adapter.EnumOutputs(i) }.ok())
        .find(|o| {
            unsafe { o.GetDesc() }
                .is_ok_and(|d| d.AttachedToDesktop.as_bool() && d.Monitor == monitor)
        })
        .ok_or("当前显卡不包含主显示器")?;
    let mut hdr_state = display_hdr::query_monitor_hdr_state(monitor);
    let use_fp16 = hdr_state.hdr_active || color_space == WinColorSpace::Hdr10PqBt2020;
    let dupl: IDXGIOutputDuplication = if use_fp16 {
        // §5.2: HDR 屏升级为 IDXGIOutput5::DuplicateOutput1 请求 FP16 高光保留采集
        let supported = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM];
        match output
            .cast::<IDXGIOutput5>()
            .and_then(|o5| unsafe { o5.DuplicateOutput1(&dev, 0, &supported) })
        {
            Ok(d) => d,
            Err(e) if color_space == WinColorSpace::Hdr10PqBt2020 => {
                return Err(format!("HDR10 DuplicateOutput1(FP16) 失败: {e}"));
            }
            Err(_) => {
                let output1: IDXGIOutput1 = output
                    .cast()
                    .map_err(|e| format!("IDXGIOutput1 失败: {e}"))?;
                unsafe { output1.DuplicateOutput(&dev) }
                    .map_err(|e| format!("DuplicateOutput 失败: {e}"))?
            }
        }
    } else {
        let output1: IDXGIOutput1 = output
            .cast()
            .map_err(|e| format!("IDXGIOutput1 失败: {e}"))?;
        unsafe { output1.DuplicateOutput(&dev) }
            .map_err(|e| format!("DuplicateOutput 失败: {e}"))?
    };
    let mut owned = CaptureSurfacePool::new(target_format);
    let mut first = false;
    let start = Instant::now();
    let mut last_hdr_poll = Instant::now();
    let mut blocked_since = None;
    while slot.current(generation) {
        unsafe { dev.GetDeviceRemovedReason() }.map_err(|e| format!("DXGI 设备失效: {e}"))?;
        if unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) } != monitor {
            return Err("主显示器已变化".into());
        }
        if last_hdr_poll.elapsed() >= Duration::from_millis(500) {
            last_hdr_poll = Instant::now();
            let next_hdr = display_hdr::query_monitor_hdr_state(monitor);
            let next_fp16 = next_hdr.hdr_active || color_space == WinColorSpace::Hdr10PqBt2020;
            if next_fp16 != use_fp16 {
                return Err("主显示器 HDR 状态变化，重建 DXGI 采集".into());
            }
            hdr_state = next_hdr;
        }
        if !first && start.elapsed() > Duration::from_secs(1) {
            return Err("DXGI 等待首帧超时".into());
        }
        if !owned.has_free_slot() {
            if blocked_since.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(350)
            {
                return Err("DXGI 暂无可写纹理".into());
            }
            slot.capture_wake.wait_ms(16);
            continue;
        }
        blocked_since = None;
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        match unsafe { dupl.AcquireNextFrame(100, &mut info, &mut resource) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
            Err(e) => return Err(format!("AcquireNextFrame 失败: {e}")),
        }
        let result = (|| -> Result<(), String> {
            if first && info.AccumulatedFrames == 0 && info.TotalMetadataBufferSize == 0 {
                return Ok(());
            }
            let input_id = slot.inputs.fetch_add(1, Ordering::Relaxed) + 1;
            let pts = slot.now_us();
            record(
                Stage::Dxgi,
                slot.stream,
                generation,
                input_id,
                pts,
                u64::from(info.AccumulatedFrames),
            );
            let tex = resource
                .ok_or("DXGI 返回空帧")?
                .cast::<ID3D11Texture2D>()
                .map_err(|e| format!("DXGI 纹理失败: {e}"))?;
            let pixels = owned.capture(
                &dev,
                &ctx,
                &tex,
                None,
                f32::from(hdr_state.sdr_white_nits),
            )?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe {
                tex.GetDesc(&mut desc);
            }
            slot.push_latest(RawCapturedFrame {
                pending_since: Instant::now(),
                generation,
                input_id,
                width: desc.Width,
                height: desc.Height,
                pts_us: pts,
                pixels,
            });
            first = true;
            Ok(())
        })();
        unsafe { dupl.ReleaseFrame() }.map_err(|e| format!("DXGI 归还帧失败: {e}"))?;
        result?;
    }
    Ok(())
}

/// Software/non-zero-copy fallback readback from a GPU NV12 texture. Never called on
/// the D3D11 zero-copy hardware encode hot path.
fn readback_nv12_surface(
    surface: &Surface,
    cache: &mut CaptureReadbackCache,
) -> Option<CapturedPixels> {
    let dev = surface.device();
    let ctx = unsafe { dev.GetImmediateContext().ok()? };
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { surface.texture.GetDesc(&mut desc) };
    let cw = desc.Width;
    let ch = desc.Height;
    if cw == 0 || ch == 0 {
        return None;
    }
    let need_recreate = match cache.nv12_staging.as_ref() {
        Some((_, w, h)) => *w != cw || *h != ch,
        None => true,
    };
    if need_recreate {
        let st_desc = D3D11_TEXTURE2D_DESC {
            Width: cw,
            Height: ch,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        cache.nv12_staging = Some((Surface::allocate(dev, &st_desc).ok()?, cw, ch));
    }
    let staging = &cache.nv12_staging.as_ref()?.0.texture;
    unsafe {
        ctx.CopyResource(staging, &surface.texture);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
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
        ctx.Unmap(staging, 0);
        Some(CapturedPixels::GpuNv12(nv12))
    }
}

/// Virtual-GPU fallback when `ID3D11VideoDevice` is unavailable: CPU BGRA staging readback.
fn readback_bgra_surface(
    surface: &Surface,
    cache: &mut CaptureReadbackCache,
) -> Option<CapturedPixels> {
    let dev = surface.device();
    let src_tex = &surface.texture;
    let ctx = unsafe { dev.GetImmediateContext().ok()? };
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { src_tex.GetDesc(&mut desc) };
    let w = desc.Width;
    let h = desc.Height;
    if w == 0 || h == 0 {
        return None;
    }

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
        cache.bgra_staging = Some((Surface::allocate(dev, &st_desc).ok()?, w, h));
    }
    let st_tex = &cache.bgra_staging.as_ref()?.0.texture;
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

        Some(CapturedPixels::Bgra {
            stride: w * 4,
            data: bgra,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn create_encoder_backend(
    codec: WinCodecKind,
    color_space: WinColorSpace,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    peak_bitrate_bps: u32,
    dev: Option<&ID3D11Device>,
    software: bool,
) -> Result<Box<dyn VideoEncoderBackend>, String> {
    if !software {
        if let Some(d) = dev {
            // Intel GPU: 10-bit Main10 HDR 与 4:4:4 (AYUV/Y410) 优先走 oneVPL 原生 D3D11 零拷贝后端
            if crate::onevpl_codec::is_intel_d3d11_device(d)
                && matches!(
                    codec,
                    WinCodecKind::Hevc10BitMain10
                        | WinCodecKind::Hevc8Bit444
                        | WinCodecKind::Hevc10Bit444
                )
            {
                match crate::onevpl_codec::OneVplHardwareEncoder::new(
                    codec,
                    color_space,
                    width,
                    height,
                    fps,
                    bitrate_bps,
                    peak_bitrate_bps,
                    d,
                ) {
                    Ok(enc) => return Ok(Box::new(enc)),
                    Err(err) if codec.is_444() => return Err(err),
                    Err(_) => {
                        // Main10 若 oneVPL 不可用则尝试 MFT Main10（仍受严格 SPS/VUI 核验保护）
                    }
                }
            }
            // NVIDIA GPU: Main10 HDR10 与 4:4:4 (AYUV / RD-057 ABGR10 PQ RGB) 优先走 NVENC 原生 D3D11 零拷贝后端
            if crate::nvenc_codec::is_nvidia_d3d11_device(d)
                && matches!(
                    codec,
                    WinCodecKind::Hevc10BitMain10
                        | WinCodecKind::Hevc8Bit444
                        | WinCodecKind::Hevc10Bit444
                )
            {
                match crate::nvenc_codec::NvencHardwareEncoder::new(
                    codec,
                    color_space,
                    width,
                    height,
                    fps,
                    bitrate_bps,
                    peak_bitrate_bps,
                    d,
                ) {
                    Ok(enc) => return Ok(Box::new(enc)),
                    Err(err) if codec.is_444() => return Err(err),
                    Err(_) => {
                        // Main10 若 NVENC 不可用则回退 MFT Main10（仍受严格 SPS/VUI 核验保护）
                    }
                }
            }
        }
    }
    if codec.is_444() {
        return Err("当前显卡未启用 4:4:4 硬件编码后端".into());
    }
    if software {
        let enc = MfHardwareEncoder::software_with_peak(
            codec,
            width,
            height,
            fps,
            bitrate_bps,
            peak_bitrate_bps,
        )?;
        Ok(Box::new(enc))
    } else {
        let enc = MfHardwareEncoder::new_with_spec(
            codec,
            color_space,
            width,
            height,
            fps,
            bitrate_bps,
            peak_bitrate_bps,
            dev,
        )?;
        Ok(Box::new(enc))
    }
}

fn run_encode_loop(
    codec: WinCodecKind,
    color_space: WinColorSpace,
    fps: u32,
    peak_bitrate_bps: u32,
    slot: &PreEncodeLatestSlot,
    on_packet: Publish,
) {
    let _com = match ComApartment::enter() {
        Ok(com) => com,
        Err(e) => {
            eprintln!("NNRemote 编码线程初始化失败: {e}");
            slot.invalidate(slot.generation.load(Ordering::Acquire));
            slot.stop();
            return;
        }
    };
    record(
        Stage::Timer,
        slot.stream,
        0,
        0,
        0,
        u64::from(slot.wake.high_resolution),
    );
    let mut previous_pts = 0;
    while !slot.stopped.load(Ordering::Acquire) {
        let next = slot.latest.lock().unwrap().take();
        let Some(frame) = next else {
            slot.wake.wait(None);
            continue;
        };
        // A new capture can publish between the previous loop and taking the slot.
        // The frame itself owns the generation. Never discard its only static picture.
        let generation = frame.generation;
        if !slot.current(generation) {
            continue;
        }
        let mut current = frame;
        // Wake the capture owner if it was waiting for the last BGRA slot.
        slot.capture_wake.signal();
        let mut failures = 0;
        while slot.current(generation) {
            let mut run = EncoderRun {
                slot,
                generation,
                on_packet: &on_packet,
                current: &mut current,
                previous_pts: &mut previous_pts,
            };
            match run.encode(codec, color_space, fps, peak_bitrate_bps, failures > 0) {
                Ok(()) => break,
                Err(e) if slot.current(generation) => {
                    failures += 1;
                    record(
                        Stage::Fallback,
                        slot.stream,
                        generation,
                        current.input_id,
                        previous_pts,
                        failures,
                    );
                    eprintln!("NNRemote 编码器已停止，尝试 {failures}: {e}");
                    (slot.on_lost)(generation);
                    if failures >= 3 {
                        // Bound automatic attempts. Only a new external request or capture
                        // generation may open another encoder.
                        while slot.current(generation) && !slot.keyframe.load(Ordering::Acquire) {
                            slot.wake.wait(None);
                        }
                        failures = 0;
                    }
                }
                Err(_) => break,
            }
        }
        drop(current);
        slot.capture_wake.signal();
    }
}

struct EncoderRun<'a> {
    slot: &'a PreEncodeLatestSlot,
    generation: u64,
    on_packet: &'a Publish,
    current: &'a mut RawCapturedFrame,
    previous_pts: &'a mut u64,
}

impl EncoderRun<'_> {
    fn bitrate(&self) -> u32 {
        match self.slot.bitrate.load(Ordering::Acquire) {
            0 => (u64::from(self.current.width) * u64::from(self.current.height) * 5)
                .clamp(2_000_000, 18_000_000) as u32,
            bps => bps.clamp(500_000, 500_000_000),
        }
    }

    fn publish(&self, packets: Vec<EncodedPacket>, wait: &mut KeyframeWait) {
        for mut packet in packets {
            if !self.slot.current(self.generation) {
                return;
            }
            packet.capture_gen = self.generation;
            if packet.is_idr {
                let stage = if wait.deadline().is_some() {
                    Stage::RecoveryIdr
                } else {
                    Stage::PeriodicIdr
                };
                record(
                    stage,
                    self.slot.stream,
                    self.generation,
                    0,
                    packet.pts_us,
                    packet.annex_b.len() as u64,
                );
                wait.received();
            }
            record(
                Stage::Output,
                self.slot.stream,
                self.generation,
                0,
                packet.pts_us,
                packet.annex_b.len() as u64,
            );
            (self.on_packet)(packet);
        }
    }

    fn encode(
        &mut self,
        codec: WinCodecKind,
        color_space: WinColorSpace,
        fps: u32,
        peak_bitrate_bps: u32,
        software: bool,
    ) -> Result<(), String> {
        let slot = self.slot;
        let gen = self.generation;
        let (width, height) = (self.current.width, self.current.height);
        let mut applied = self.bitrate();
        let mut last_rejected_bitrate: Option<(u32, Instant)> = None;
        let dev = match &self.current.pixels {
            CapturedPixels::BgraSurface(surface)
            | CapturedPixels::GpuEncodedSurface { surface, .. } => Some(surface.device()),
            _ => None,
        };
        let mut enc = create_encoder_backend(
            codec,
            color_space,
            width,
            height,
            fps,
            applied,
            peak_bitrate_bps,
            dev,
            software,
        )?;
        enc.arm(slot.wake.clone());
        let cfg_status = enc.config_status();
        record(
            if enc.is_hardware() {
                Stage::Hardware
            } else {
                Stage::Software
            },
            slot.stream,
            gen,
            0,
            0,
            u64::from(fps),
        );
        record(
            Stage::Config,
            slot.stream,
            gen,
            0,
            0,
            u64::from(cfg_status.rate_control_configured)
                | (u64::from(enc.needs_poll()) << 1)
                | (u64::from(enc.supports_d3d11_zero_copy()) << 2)
                | (u64::from(cfg_status.gop_configured) << 3)
                | (u64::from(cfg_status.max_bitrate_configured) << 4),
        );
        let mut cache = CaptureReadbackCache::default();
        let mut cadence = Cadence::new(fps);
        let mut wait = KeyframeWait::default();
        let mut last_request = Instant::now();
        let mut force = true;
        let mut busy_since = None;
        wait.request(last_request);
        while slot.current(gen) {
            let was_ready = enc.can_submit();
            let before_inflight = enc.in_flight();
            self.publish(enc.poll()?, &mut wait);
            if enc.in_flight() < before_inflight {
                slot.capture_wake.signal();
            }
            if !slot.current(gen) {
                break;
            }
            let now = Instant::now();
            if !was_ready && enc.can_submit() {
                record(Stage::InputCredit, slot.stream, gen, 0, slot.now_us(), 0);
            }
            if wait.expired(now) || enc.deadline().is_some_and(|t| now >= t) {
                return Err("等待有效图像或编码缓冲归还超时".into());
            }
            if slot.keyframe.swap(false, Ordering::AcqRel) {
                force = true;
                wait.request(now);
            }
            if wait.retry_due(now, last_request) {
                force = true;
            }
            let pending = slot.latest.lock().unwrap().is_some();
            let due = cadence.due(now);
            let work = force || pending;
            let ready = enc.can_submit();
            let mut deadline = wait.deadline().into_iter().chain(enc.deadline()).min();
            let mut wake_at = |t: Instant| {
                deadline = Some(deadline.map_or(t, |d| d.min(t)));
            };
            if wait.deadline().is_some() && !force {
                wake_at(last_request + Duration::from_millis(80));
            }
            if work && !ready {
                let expiry = *busy_since.get_or_insert(now) + WATCHDOG;
                if now >= expiry {
                    return Err("等待编码器输入许可超时".into());
                }
                wake_at(expiry);
            } else {
                busy_since = None;
                if pending && !force {
                    wake_at(due);
                }
            }

            if !ready || !work || (!force && now < due) {
                if enc.has_reapable() {
                    wake_at(now + Duration::from_millis(1));
                }
                if enc.needs_poll()
                    && (work || enc.deadline().is_some() || wait.deadline().is_some())
                {
                    wake_at(now + Duration::from_millis(4));
                }
                let timing_frame = pending && ready && !force && deadline == Some(due);
                slot.wake.wait(deadline);
                if timing_frame {
                    if let Some(late) = Instant::now().checked_duration_since(due) {
                        record(
                            Stage::Wake,
                            slot.stream,
                            gen,
                            0,
                            slot.now_us(),
                            late.as_micros() as u64,
                        );
                    }
                }
                continue;
            }

            // Nothing is dequeued or converted while input credits/slots are unavailable.
            let pick_time = Instant::now();
            let next = slot.latest.lock().unwrap().take();
            let fresh = next.is_some();
            if let Some(frame) = next {
                if frame.generation != gen {
                    slot.push_latest(frame);
                    break;
                }
                *self.current = frame;
                slot.capture_wake.signal();
            }
            if !slot.current(gen) {
                break;
            }
            let bitrate = self.bitrate();
            let recently_rejected = last_rejected_bitrate.is_some_and(|(r, at)| {
                r == bitrate && at.elapsed() < Duration::from_secs(1)
            });
            if bitrate != applied && !recently_rejected {
                let accepted = enc.set_bitrate(bitrate);
                record(
                    if accepted {
                        Stage::Bitrate
                    } else {
                        Stage::BitrateRejected
                    },
                    slot.stream,
                    gen,
                    self.current.input_id,
                    slot.now_us(),
                    u64::from(bitrate),
                );
                if accepted {
                    applied = bitrate;
                    last_rejected_bitrate = None;
                } else {
                    // 严禁在 set_bitrate 返回 false 时推进本地 applied（§4.1），同时退避 1s 防每帧空转
                    last_rejected_bitrate = Some((bitrate, Instant::now()));
                }
            }
            let converted = match &self.current.pixels {
                CapturedPixels::GpuEncodedSurface { surface, format }
                    if !enc.supports_d3d11_zero_copy() =>
                {
                    if *format != GpuInputFormat::Nv12 {
                        return Err("10-bit/4:4:4 编码要求 D3D11 零拷贝硬编".into());
                    }
                    Some(
                        readback_nv12_surface(surface, &mut cache)
                            .ok_or("采集帧 NV12 回读失败")?,
                    )
                }
                CapturedPixels::BgraSurface(surface) => Some(
                    readback_bgra_surface(surface, &mut cache)
                        .ok_or("采集帧 BGRA 回读失败")?,
                ),
                _ => None,
            };
            let candidate = if fresh || *self.previous_pts == 0 {
                self.current.pts_us
            } else {
                slot.now_us()
            };
            let pts = next_pts(candidate, *self.previous_pts);
            if !slot.current(gen) {
                break;
            }
            let submitted = Instant::now();
            if force {
                enc.request_keyframe();
                last_request = submitted;
                force = false;
            }
            let pending_since = if fresh {
                self.current.pending_since
            } else {
                pick_time
            };
            let (late, skipped) = cadence.submitted(pick_time, pending_since);
            let input = self.current.input_id;
            record(
                Stage::Cadence,
                slot.stream,
                gen,
                input,
                pts,
                late.as_micros() as u64,
            );
            if skipped > 0 {
                record(Stage::Skipped, slot.stream, gen, input, pts, skipped);
            }
            record(
                Stage::Submit,
                slot.stream,
                gen,
                input,
                pts,
                enc.is_hardware() as u64,
            );
            *self.previous_pts = pts;
            let packets = match converted.as_ref().unwrap_or(&self.current.pixels) {
                CapturedPixels::GpuEncodedSurface { surface, format } => {
                    if *format != enc.input_format() {
                        return Err(format!(
                            "采集纹理格式 ({format:?}) 与编码器输入格式 ({:?}) 不一致",
                            enc.input_format()
                        ));
                    }
                    enc.encode_surface(surface.clone(), pts)
                }
                CapturedPixels::GpuNv12(data) => enc.encode_cpu(
                    CpuFrameView::Nv12 {
                        data,
                        coded_width: align16(width),
                        coded_height: align16(height),
                    },
                    pts,
                ),
                CapturedPixels::Bgra { stride, data } => enc.encode_cpu(
                    CpuFrameView::Bgra {
                        data,
                        width,
                        height,
                        stride: *stride as usize,
                    },
                    pts,
                ),
                CapturedPixels::BgraSurface(_) => return Err("未转换采集帧".into()),
            }?;
            record(
                Stage::InFlight,
                slot.stream,
                gen,
                input,
                pts,
                enc.in_flight() as u64,
            );
            self.publish(packets, &mut wait);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// 不依赖真实桌面。输入仅一帧合成的 NV12，覆盖异步首帧和静止时请求新段。
    #[test]
    fn idle_h264_source_can_start_and_restart_a_segment() {
        // 模拟应用先在其他线程探测媒体能力，再单独启动编码线程。
        let _ = crate::mf_codec::probe_hevc_hardware();
        let slot = Arc::new(PreEncodeLatestSlot::new(1, 2_000_000, Arc::new(|_| {})).unwrap());
        let (tx, rx) = mpsc::channel();
        let worker = {
            let slot = slot.clone();
            thread::spawn(move || {
                run_encode_loop(
                    WinCodecKind::H264,
                    WinColorSpace::SdrBt709,
                    30,
                    0,
                    &slot,
                    Arc::new(move |pkt| {
                        if pkt.is_idr {
                            let _ = tx.send(pkt);
                        }
                    }),
                );
            })
        };
        slot.push_latest(RawCapturedFrame {
            pending_since: Instant::now(),
            generation: 1,
            input_id: 0,
            width: 640,
            height: 480,
            pts_us: 1,
            pixels: CapturedPixels::GpuNv12(vec![128; 640 * 480 * 3 / 2]),
        });
        let first = rx.recv_timeout(Duration::from_secs(5));
        slot.request_keyframe();
        let next = rx.recv_timeout(Duration::from_secs(5));
        slot.stop();
        worker.join().unwrap();

        let first = first.expect("单帧静止桌面没有输出首个 IDR");
        let next = next.expect("静止期间请求 IDR 后没有输出");
        assert!(next.pts_us > first.pts_us);
        for packet in [first, next] {
            assert_eq!((packet.coded_width, packet.coded_height), (640, 480));
            // 每个新段都应能独立建立解码器，不能依赖上一段缓存的参数集。
            let mut fresh = crate::encoder_stream::EncoderStream::default();
            assert!(matches!(
                fresh.packet(packet.codec, packet.annex_b.to_vec()),
                Ok(Some((true, _)))
            ));
        }
    }
}
