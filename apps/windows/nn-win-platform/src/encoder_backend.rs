//! 统一硬件编码后端抽象（§6.1 & RD-030）：
//! - 在采集纹理池分配之前由协商的 `(VideoCodec, VideoColorSpace, GPU 适配器)` 确定 `GpuInputFormat`；
//! - `CpuFrameView` 显式区分 `Nv12`（非零拷贝 GPU 回读或静止源合成测试）与 `Bgra`（无 VideoDevice CPU 回退），
//!   严禁把 NV12 误当 BGRA 二次转换；
//! - 承接 Media Foundation（4:2:0 8/10-bit）、Intel oneVPL（4:4:4 8/10-bit）与 NVIDIA NVENC（4:4:4 8/10-bit）。

use crate::capture_surface::Surface;
use crate::types::{EncodedPacket, WinCodecKind, WinColorSpace};
use crate::video_wake::EncoderWake;
use std::sync::Arc;
use std::time::Instant;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_AYUV, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_P010,
    DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_Y410,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GpuInputFormat {
    /// 4:2:0 8-bit SDR（MFT / oneVPL / NVENC）
    Nv12,
    /// 4:2:0 10-bit HDR / SDR（MFT / oneVPL / NVENC）
    P010,
    /// 4:4:4 8-bit SDR（oneVPL；NVENC 可选）
    Ayuv,
    /// 4:4:4 10-bit HDR / SDR（oneVPL）
    Y410,
    /// 4:4:4 8-bit 备选直入（NVENC）
    Bgra8,
    /// 4:4:4 10-bit 打包单平面 PQ RGB 直入（NVENC，RD-057 前置分流）
    Abgr10,
}

#[allow(dead_code)]
impl GpuInputFormat {
    pub(crate) fn dxgi_format(self) -> DXGI_FORMAT {
        match self {
            Self::Nv12 => DXGI_FORMAT_NV12,
            Self::P010 => DXGI_FORMAT_P010,
            Self::Ayuv => DXGI_FORMAT_AYUV,
            Self::Y410 => DXGI_FORMAT_Y410,
            Self::Bgra8 => DXGI_FORMAT_B8G8R8A8_UNORM,
            Self::Abgr10 => DXGI_FORMAT_R10G10B10A2_UNORM,
        }
    }

    pub(crate) fn is_10bit(self) -> bool {
        matches!(self, Self::P010 | Self::Y410 | Self::Abgr10)
    }

    pub(crate) fn is_444(self) -> bool {
        matches!(self, Self::Ayuv | Self::Y410 | Self::Bgra8 | Self::Abgr10)
    }

    /// 给定目标编码档位、色彩空间与是否偏好 NVENC RGB 路径，返回所需的 GPU 输入格式。
    pub(crate) fn for_codec(
        codec: WinCodecKind,
        _color: WinColorSpace,
        prefer_nvenc_rgb: bool,
    ) -> Self {
        match codec {
            WinCodecKind::H264 | WinCodecKind::Hevc => Self::Nv12,
            WinCodecKind::Hevc10BitMain10 => Self::P010,
            WinCodecKind::Hevc8Bit444 => Self::Ayuv,
            WinCodecKind::Hevc10Bit444 => {
                if prefer_nvenc_rgb {
                    Self::Abgr10
                } else {
                    Self::Y410
                }
            }
        }
    }
}

/// 跨模块 crate 内部 CPU 帧视图（RD-030：不暴露 capture.rs 私有 CapturedPixels，显式区分两类既有回退布局）。
#[allow(dead_code)]
pub(crate) enum CpuFrameView<'a> {
    /// 非零拷贝 GPU 回读或合成紧致 NV12（按编码对齐尺寸直交 NV12 编码入口，禁止再当 BGRA 转换）
    Nv12 {
        data: &'a [u8],
        coded_width: u32,
        coded_height: u32,
    },
    /// 无 ID3D11VideoDevice 时的 CPU BGRA 回退（带行步长）
    Bgra {
        data: &'a [u8],
        width: u32,
        height: u32,
        stride: usize,
    },
}

/// 保留既有三项编码器配置诊断状态供 trace 与回落使用。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct EncoderConfigStatus {
    pub rate_control_configured: bool,
    pub gop_configured: bool,
    pub max_bitrate_configured: bool,
}

#[allow(dead_code)]
pub(crate) trait VideoEncoderBackend: Send {
    fn input_format(&self) -> GpuInputFormat;
    fn config_status(&self) -> EncoderConfigStatus;
    fn is_hardware(&self) -> bool;
    fn supports_d3d11_zero_copy(&self) -> bool;
    fn arm(&mut self, wake: Arc<EncoderWake>);
    fn can_submit(&self) -> bool;
    fn in_flight(&self) -> usize;
    fn has_reapable(&self) -> bool;
    fn needs_poll(&self) -> bool;
    fn deadline(&self) -> Option<Instant>;
    fn request_keyframe(&mut self);
    fn set_bitrate(&mut self, bitrate_bps: u32) -> bool;
    fn encode_surface(
        &mut self,
        surface: Arc<Surface>,
        pts_us: u64,
    ) -> Result<Vec<EncodedPacket>, String>;
    fn encode_cpu(
        &mut self,
        frame: CpuFrameView<'_>,
        pts_us: u64,
    ) -> Result<Vec<EncodedPacket>, String>;
    fn poll(&mut self) -> Result<Vec<EncodedPacket>, String>;
}
