//! Budget charged before allocation, retained by in-flight samples across pipeline teardown.
use crate::video_wake::Event;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Query, ID3D11Texture2D,
    D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_TEXTURE2D_DESC,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter3, IDXGIDevice, IDXGIDevice2, IDXGIFactory1,
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
};
use windows_core::Interface;

/// Track A (RD-038): 自有采集/转换纹理池配额上限（1536 MiB）。
/// 覆盖 2 路 4K 4:4:4 在播 + 2 路影子准备的自有 8 槽输出池（4 * 253.125 = 1012.5 MiB）。
pub const MAX_TEXTURE_BYTES: u64 = 1536 * 1024 * 1024;

/// Track B (RD-038): 含 WGC/DXGI 外部源池的总采集表面显存预算上限（2048 MiB）。
/// 覆盖 2 路 4K HDR 4:4:4 并发热切（4 * (253.125 + 189.844) = 1771.875 MiB <= 2048 MiB）。
pub const TOTAL_CAPTURE_VRAM_BUDGET: u64 = 2048 * 1024 * 1024;

static TEXTURE_BYTES: AtomicU64 = AtomicU64::new(0);

/// 当前进程内已分配的自有采集/转换纹理总字节数（全部退订并回收后必须精确归 0）。
pub fn current_owned_texture_bytes() -> u64 {
    TEXTURE_BYTES.load(Ordering::Acquire)
}

/// 按真实 DXGI_FORMAT 精确计算单张 2D 纹理的显存字节占用（RD-038）。
pub fn surface_bytes_for_format(width: u32, height: u32, format: DXGI_FORMAT) -> u64 {
    let pixels = u64::from(width) * u64::from(height);
    if format == DXGI_FORMAT_NV12 {
        pixels * 3 / 2
    } else if format == DXGI_FORMAT_P010 {
        pixels * 3
    } else if format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        pixels * 8
    } else {
        // AYUV / Y410 / B8G8R8A8_UNORM / R8G8B8A8_UNORM / R10G10B10A2_UNORM
        pixels * 4
    }
}

/// 估算某目标规格的 8 槽自有输出池与 3 槽外部 WGC 源池显存占用（字节）。
pub fn estimate_capture_vram_bytes(
    width: u32,
    height: u32,
    is_10bit: bool,
    is_444: bool,
    hdr_source_active: bool,
) -> (u64, u64) {
    let cw = (width.max(16) + 15) & !15;
    let ch = (height.max(16) + 15) & !15;
    let pixels = u64::from(cw) * u64::from(ch);
    let per_out = if is_444 {
        pixels * 4
    } else if is_10bit {
        pixels * 3
    } else {
        pixels * 3 / 2
    };
    let owned_pool = per_out * 8;
    let src_pixels = u64::from(width.max(16)) * u64::from(height.max(16));
    let wgc_external = if hdr_source_active {
        src_pixels * 8 * 3
    } else {
        src_pixels * 4 * 3
    };
    (owned_pool, wgc_external)
}

/// 查询当前 D3D11 设备所属 GPU 适配器的可用本地显存余量（字节，`IDXGIAdapter3::QueryVideoMemoryInfo`）。
pub fn query_adapter_vram_available_bytes(device: &ID3D11Device) -> Option<u64> {
    let dxgi_dev: IDXGIDevice = device.cast().ok()?;
    let adapter = unsafe { dxgi_dev.GetAdapter().ok()? };
    let adapter3: IDXGIAdapter3 = adapter.cast().ok()?;
    let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    unsafe {
        adapter3
            .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
            .ok()?;
    }
    if info.Budget == 0 {
        return None;
    }
    Some(info.Budget.saturating_sub(info.CurrentUsage))
}

/// 查询默认主 GPU 适配器的可用本地显存余量（字节），用于启动采集前的 Track B 预算预检。
pub fn query_default_adapter_vram_available_bytes() -> Option<u64> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1().ok()? };
    let adapter = unsafe { factory.EnumAdapters1(0).ok()? };
    let adapter3: IDXGIAdapter3 = adapter.cast().ok()?;
    let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    unsafe {
        adapter3
            .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
            .ok()?;
    }
    if info.Budget == 0 {
        return None;
    }
    Some(info.Budget.saturating_sub(info.CurrentUsage))
}

struct Charge(u64);
impl Drop for Charge {
    fn drop(&mut self) {
        TEXTURE_BYTES.fetch_sub(self.0, Ordering::AcqRel);
    }
}

pub(crate) struct Surface {
    pub(crate) texture: ID3D11Texture2D,
    device: ID3D11Device,
    gpu_query: Option<ID3D11Query>,
    gpu_pending: AtomicBool,
    _charge: Charge,
}

impl Surface {
    pub(crate) fn allocate(
        device: &ID3D11Device,
        desc: &D3D11_TEXTURE2D_DESC,
    ) -> Result<Arc<Self>, String> {
        let (w, h) = (desc.Width, desc.Height);
        if !(1..=16384).contains(&w) || !(1..=16384).contains(&h) {
            return Err("采集纹理尺寸越界".into());
        }
        let bytes = surface_bytes_for_format(w, h, desc.Format);
        TEXTURE_BYTES
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n + bytes <= MAX_TEXTURE_BYTES).then_some(n + bytes)
            })
            .map_err(|_| "采集纹理预算已满")?;
        let charge = Charge(bytes);
        let mut texture = None;
        unsafe { device.CreateTexture2D(desc, None, Some(&mut texture)) }
            .map_err(|e| format!("创建采集纹理失败: {e}"))?;
        let q_desc = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            MiscFlags: 0,
        };
        let mut gpu_query = None;
        let _ = unsafe { device.CreateQuery(&q_desc, Some(&mut gpu_query)) };
        Ok(Arc::new(Self {
            texture: texture.ok_or("空采集纹理")?,
            device: device.clone(),
            gpu_query,
            gpu_pending: AtomicBool::new(false),
            _charge: charge,
        }))
    }

    pub(crate) fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// Record a non-blocking GPU completion marker for commands already submitted on `ctx`.
    pub(crate) fn mark_gpu_work(&self, ctx: &ID3D11DeviceContext) {
        if let Some(query) = &self.gpu_query {
            unsafe { ctx.End(query) };
        }
        self.gpu_pending.store(true, Ordering::Release);
    }

    /// Non-blocking completion check for this surface's own GPU work. Never drains later frames.
    pub(crate) fn poll_gpu_complete(&self) -> Result<bool, String> {
        unsafe { self.device.GetDeviceRemovedReason() }
            .map_err(|e| format!("GPU 设备已移除: {e}"))?;
        if !self.gpu_pending.load(Ordering::Acquire) {
            return Ok(true);
        }
        let Some(query) = &self.gpu_query else {
            self.finish()?;
            self.gpu_pending.store(false, Ordering::Release);
            return Ok(true);
        };
        let ctx = unsafe { self.device.GetImmediateContext() }
            .map_err(|e| format!("获取 GPU 上下文失败: {e}"))?;
        let mut done: i32 = 0;
        let res = unsafe {
            ctx.GetData(
                query,
                Some((&mut done as *mut i32).cast()),
                std::mem::size_of::<i32>() as u32,
                D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
            )
        };
        if res.is_err() {
            unsafe { self.device.GetDeviceRemovedReason() }
                .map_err(|e| format!("GPU 设备已移除: {e}"))?;
            return Err("查询 GPU 纹理完成状态失败".into());
        }
        if done != 0 {
            self.gpu_pending.store(false, Ordering::Release);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    // Fallback synchronous drain only when event queries are unavailable.
    // Must be called without a pool lock. A removed device also signals the DXGI event.
    pub(crate) fn finish(&self) -> Result<(), String> {
        let event = Event::new()?;
        let dxgi: IDXGIDevice2 = self
            .device
            .cast()
            .map_err(|e| format!("IDXGIDevice2: {e}"))?;
        unsafe { dxgi.EnqueueSetEvent(event.handle()) }
            .map_err(|e| format!("等待 GPU 失败: {e}"))?;
        if !event.wait_ms(100) {
            return Err("GPU 未在时限内归还纹理".into());
        }
        unsafe { self.device.GetDeviceRemovedReason() }.map_err(|e| format!("GPU 设备已移除: {e}"))
    }
}
