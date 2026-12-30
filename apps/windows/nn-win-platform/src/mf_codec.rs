//! Windows Media Foundation 硬件低延迟视频编解码器（H.264 8-bit 必选底线 + HEVC 8-bit Main 按硬件试建协商）：
//! - 通过 `MFTEnumEx` 优先激活 GPU 硬件 MFT（`MFT_ENUM_FLAG_HARDWARE`），无硬编环境（如无 GPU 虚拟机）自动回落系统同步/异步 MFT；
//! - 编码器强制开启 `CODECAPI_AVLowLatencyMode` / `MF_LOW_LATENCY` 与 `0 B-Frame`，16px 对齐 NV12 输入，输出标准 Annex-B 码流；
//! - 解码器低延迟接收 Annex-B 访问单元，解码输出 NV12 并转换为 BGRA 帧交付 D3D11 SwapChain。

use crate::capture_surface::Surface;
use crate::encoder_backend::{CpuFrameView, EncoderConfigStatus, GpuInputFormat, VideoEncoderBackend};
use crate::encoder_stream::{parse_hevc_sps_from_annex_b, EncoderStream};
use crate::pacing::{InFlight, Ticket};
use crate::{mf_callbacks, video_wake::EncoderWake};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, eAVEncCommonRateControlMode_LowDelayVBR,
    eAVEncCommonRateControlMode_PeakConstrainedVBR, IMF2DBuffer, IMFActivate, IMFDXGIDeviceManager,
    IMFMediaBuffer, IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform, MEError,
    METransformHaveOutput, METransformNeedInput, MFCreateDXGIDeviceManager,
    MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateTrackedSample, MFMediaType_Video, MFNominalRange_16_235, MFStartup, MFTEnumEx,
    MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoFormat_P010,
    MFVideoFormat_RGB32, MFVideoPrimaries_BT2020, MFVideoPrimaries_BT709, MFVideoTransFunc_2084,
    MFVideoTransFunc_709, MFVideoTransferMatrix_BT2020_10, MFVideoTransferMatrix_BT709,
    MFSTARTUP_NOSOCKET, MFT_CATEGORY_VIDEO_DECODER, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_INFO, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO,
    MF_EVENT_FLAG_NO_WAIT, MF_E_NO_EVENTS_AVAILABLE, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_LEVEL,
    MF_MT_MPEG2_PROFILE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX,
    MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows_core::{Interface, GUID};

use crate::types::{
    DecodedBgraFrame, DecodedPixelFormat, EncodedPacket, WinCodecKind, WinColorSpace,
};

// CODECAPI GUID 常量（来自 Microsoft `codecapi.h` 标准定义）
const CODECAPI_AV_LOW_LATENCY_MODE: GUID = GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);
const CODECAPI_AV_ENC_COMMON_LOW_LATENCY: GUID =
    GUID::from_u128(0x9d3ecd55_89e8_490a_970a_0c9548d5a56e);
const CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE: GUID =
    GUID::from_u128(0x1c0608e9_370c_4710_8a58_cb6181c42423);
const CODECAPI_AV_ENC_COMMON_MEAN_BITRATE: GUID =
    GUID::from_u128(0xf7222374_2144_4815_b550_a37f8e12ee52);
const CODECAPI_AV_ENC_COMMON_MAX_BITRATE: GUID =
    GUID::from_u128(0x9651eae4_39b9_4ebf_85ef_d7f444ec7465);
const CODECAPI_AV_ENC_COMMON_BUFFER_SIZE: GUID =
    GUID::from_u128(0x0db96574_b6a4_4c8b_8106_3773de0310cd);
const CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED: GUID =
    GUID::from_u128(0x98332df8_03cd_476b_89fa_3f9e442dec9f);
const CODECAPI_AV_ENC_MPV_DEFAULT_BPICTURE_COUNT: GUID =
    GUID::from_u128(0x8d390aac_dc5c_4200_b57f_814d04babab2);
const CODECAPI_AV_ENC_MPV_GOP_SIZE: GUID = GUID::from_u128(0x95f31b26_95a4_41aa_9303_246a7fc6eef1);
const CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME: GUID =
    GUID::from_u128(0x398c1b98_8353_475a_9ef2_8f265d260345);
const CODECAPI_AV_ENC_VIDEO_KEY_FRAME_DISTANCE: GUID =
    GUID::from_u128(0x2987123a_ba93_4704_b489_ec1e5f25292c);
const CODECAPI_AV_ENC_VIDEO_MAX_NUM_REF_FRAME: GUID =
    GUID::from_u128(0x964829ed_94f9_43b4_b74d_ef40944b69a0);

const GOP_SECONDS: u32 = 5;
const LOW_LATENCY_QUALITY_VS_SPEED: u32 = 0;

const E_AV_ENC_H264_VPROFILE_MAIN: u32 = 77;
const E_AV_ENC_H265_VPROFILE_MAIN_420_8: u32 = 1;
const E_AV_ENC_H265_VPROFILE_MAIN_420_10: u32 = 2;
const E_AV_ENC_H265_VLEVEL_6_1: u32 = 183;
const E_AV_ENC_H265_VLEVEL_6_2: u32 = 186;
/// High Tier 属性（CODECAPI_AVEncH265VProfileTier，用于 4K > 120 fps 或 > 120 Mbps 突破 Main Tier 240 Mbps 上限）
const CODECAPI_AV_ENC_H265_TIER: GUID = GUID::from_u128(0x1e5c8f39_a47c_41a8_a4b1_0ec992b106c1);
const MF_VIDEO_INTERLACE_PROGRESSIVE: u32 = 2;
pub const MAX_ENCODER_BITRATE_BPS: u32 = 500_000_000;

static MF_INIT: OnceLock<bool> = OnceLock::new();

// COM 初始化属于调用线程，不能随进程级 MFStartup 一起放进 OnceLock。
pub(crate) struct ComApartment(bool, std::marker::PhantomData<*const ()>);

impl ComApartment {
    pub(crate) fn enter() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr != RPC_E_CHANGED_MODE {
            hr.ok().map_err(|e| format!("初始化 COM 失败: {e}"))?;
        }
        Ok(Self(hr.is_ok(), std::marker::PhantomData))
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

pub fn ensure_mf_started() -> Result<(), String> {
    let ok = *MF_INIT.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_ok() });
    if ok {
        Ok(())
    } else {
        Err("MFStartup 初始化失败".into())
    }
}

/// 真实探测本机是否具备 HEVC 8-bit 硬件编码 MFT（用于被控端向支持 HEVC 解码的控制端共享画面）。
pub fn probe_hevc_hardware_encoder() -> bool {
    let Ok(_com) = ComApartment::enter() else {
        return false;
    };
    if ensure_mf_started().is_err() {
        return false;
    }
    let has_enc = find_mft_activate(
        MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0,
        None,
        Some(MFVideoFormat_HEVC),
    )
    .is_some();
    if !has_enc {
        return false;
    }
    let d3d = crate::capture::create_d3d11_device().ok();
    MfHardwareEncoder::create(
        WinCodecKind::Hevc,
        WinColorSpace::SdrBt709,
        640,
        480,
        60,
        2_000_000,
        0,
        d3d.as_ref().map(|(dev, _)| dev),
        true,
    )
    .is_ok()
}

/// 真实探测本机是否支持 10-bit HEVC Main10 + P010 + BT.2020 ST.2084 PQ 硬件编码，
/// 返回通过 4K 真帧 SPS/VUI 校验后的最高可用 HDR10 帧率档位（`Some(144)` / `Some(60)` / `None`）。
pub fn probe_hevc_main10_hdr_hardware_encoder() -> Option<u32> {
    // Intel GPU 优先走 oneVPL，NVIDIA GPU 优先走 NVENC（均原生写入 9/16/9 VUI + High Tier）
    if let Some(fps) = crate::onevpl_codec::probe_onevpl_encoder(
        WinCodecKind::Hevc10BitMain10,
        WinColorSpace::Hdr10PqBt2020,
    ) {
        return Some(fps);
    }
    if let Some(fps) = crate::nvenc_codec::probe_nvenc_encoder(
        WinCodecKind::Hevc10BitMain10,
        WinColorSpace::Hdr10PqBt2020,
    ) {
        return Some(fps);
    }
    let Ok(_com) = ComApartment::enter() else {
        return None;
    };
    if ensure_mf_started().is_err() {
        return None;
    }
    let Ok((dev, ctx)) = crate::capture::create_d3d11_device() else {
        return None;
    };
    // 1. 先实测离线 cs_5_0 / 双 Pass RTV 的 scRGB -> P010 GPU 色块转换与回读（失败关闭）
    let Ok(path_mode) = crate::hdr_shader::verify_gpu_conversion_readback(
        &dev,
        &ctx,
        crate::hdr_shader::HdrConvertMode::ScrgbToP010,
    ) else {
        return None;
    };
    let Ok((_, bind_flags)) = crate::hdr_shader::HdrShaderPipeline::choose_path_and_bind_flags(
        &dev,
        crate::hdr_shader::HdrConvertMode::ScrgbToP010,
    ) else {
        return None;
    };
    let _ = path_mode;

    // 2. 分档实测 4K 144 fps 与 4K 60 fps：创建零拷贝 Main10 MFT 并产出 1 张经 SPS/VUI 校验通过的真实 IDR
    let max_fps_cap = crate::capture::capture_fps_limit();
    let tiers: &[u32] = if max_fps_cap >= 144 { &[144, 60] } else { &[60] };
    tiers
        .iter()
        .find(|&&fps| probe_single_main10_tier(&dev, &ctx, bind_flags, fps).is_ok())
        .copied()
}

fn probe_single_main10_tier(
    dev: &ID3D11Device,
    ctx: &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    bind_flags: u32,
    fps: u32,
) -> Result<(), String> {
    use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT};
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_P010, DXGI_SAMPLE_DESC};

    let peak = if fps > 60 { 180_000_000 } else { 75_000_000 };
    let mut enc = MfHardwareEncoder::create(
        WinCodecKind::Hevc10BitMain10,
        WinColorSpace::Hdr10PqBt2020,
        3840,
        2160,
        fps,
        25_000_000,
        peak,
        Some(dev),
        true,
    )?;
    if !enc.supports_d3d11_zero_copy() {
        return Err("Main10 编码器未启用 D3D11 零拷贝".into());
    }
    let wake = Arc::new(EncoderWake::new()?);
    enc.arm(wake.clone());

    let p010_desc = D3D11_TEXTURE2D_DESC {
        Width: 3840,
        Height: 2160,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_P010,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind_flags,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let surface = Surface::allocate(dev, &p010_desc)?;
    surface.mark_gpu_work(ctx);
    unsafe { ctx.Flush() };

    let deadline = Instant::now() + Duration::from_millis(1200);
    let mut submitted = false;
    while Instant::now() < deadline {
        for pkt in enc.poll()? {
            if pkt.is_idr {
                let sps = parse_hevc_sps_from_annex_b(&pkt.annex_b)
                    .ok_or("Main10 探测首帧缺少 HEVC SPS")?;
                if sps.matches_target(WinCodecKind::Hevc10BitMain10, WinColorSpace::Hdr10PqBt2020) {
                    return Ok(());
                }
                return Err(format!("Main10 探测 SPS/VUI 不匹配: {sps:?}"));
            }
        }
        if !submitted && enc.can_submit() {
            for pkt in enc.encode_surface(surface.clone(), 1000)? {
                if pkt.is_idr {
                    let sps = parse_hevc_sps_from_annex_b(&pkt.annex_b)
                        .ok_or("Main10 探测首帧缺少 HEVC SPS")?;
                    if sps.matches_target(
                        WinCodecKind::Hevc10BitMain10,
                        WinColorSpace::Hdr10PqBt2020,
                    ) {
                        return Ok(());
                    }
                    return Err(format!("Main10 探测 SPS/VUI 不匹配: {sps:?}"));
                }
            }
            submitted = true;
        }
        wake.wait(Some(Instant::now() + Duration::from_millis(4)));
    }
    Err(format!("Main10 4K@{fps} 探测未在时限内产出合格 IDR"))
}

/// 真实探测本机是否同时具备 HEVC 8-bit 硬件编码与解码 MFT（绝不空口声明）。
pub fn probe_hevc_hardware() -> bool {
    let Ok(_com) = ComApartment::enter() else {
        return false;
    };
    if ensure_mf_started().is_err() {
        return false;
    }
    let has_dec = find_mft_activate(
        MFT_CATEGORY_VIDEO_DECODER,
        MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0,
        Some(MFVideoFormat_HEVC),
        None,
    )
    .is_some();
    has_dec
        && probe_hevc_hardware_encoder()
        && MfHardwareDecoder::new(WinCodecKind::Hevc, 640, 480).is_ok()
}

fn pack_u64(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

fn align16(v: u32) -> u32 {
    let v = v.max(16);
    (v + 15) & !15
}

fn find_mft_activates(
    category: GUID,
    flags: i32,
    input_subtype: Option<GUID>,
    output_subtype: Option<GUID>,
) -> Vec<IMFActivate> {
    let in_info = input_subtype.map(|sub| MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: sub,
    });
    let out_info = output_subtype.map(|sub| MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: sub,
    });

    unsafe {
        let mut activates_ptr: *mut Option<IMFActivate> = ptr::null_mut();
        let mut count: u32 = 0;
        let hr = MFTEnumEx(
            category,
            windows::Win32::Media::MediaFoundation::MFT_ENUM_FLAG(flags),
            in_info.as_ref().map(|x| x as *const _),
            out_info.as_ref().map(|x| x as *const _),
            &mut activates_ptr,
            &mut count,
        );
        if hr.is_err() || activates_ptr.is_null() || count == 0 {
            return Vec::new();
        }
        let slice = std::slice::from_raw_parts_mut(activates_ptr, count as usize);
        let list: Vec<IMFActivate> = slice.iter_mut().filter_map(Option::take).collect();
        CoTaskMemFree(Some(activates_ptr as *const _));
        list
    }
}

fn find_mft_activate(
    category: GUID,
    flags: i32,
    input_subtype: Option<GUID>,
    output_subtype: Option<GUID>,
) -> Option<IMFActivate> {
    find_mft_activates(category, flags, input_subtype, output_subtype)
        .into_iter()
        .next()
}

fn activate_video_mft(
    category: GUID,
    input_subtype: Option<GUID>,
    output_subtype: Option<GUID>,
) -> Result<(IMFTransform, bool), String> {
    // 1. 优先硬件 MFT（GPU NVENC / QuickSync / AMF）
    let hw_flags = MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0;
    if let Some(act) = find_mft_activate(category, hw_flags, input_subtype, output_subtype) {
        if let Ok(mft) = unsafe { act.ActivateObject::<IMFTransform>() } {
            return Ok((mft, true));
        }
    }
    // 2. 回退系统同步/异步 MFT（确保虚拟机/无硬编环境可用）
    let sw_flags =
        MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_ASYNCMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0;
    let act = find_mft_activate(category, sw_flags, input_subtype, output_subtype)
        .ok_or_else(|| "未找到匹配的 Media Foundation 视频编解码器 MFT".to_string())?;
    let mft = unsafe { act.ActivateObject::<IMFTransform>() }
        .map_err(|e| format!("激活 MFT 失败: {e}"))?;
    Ok((mft, false))
}

struct EncoderActivation(IMFActivate);

impl Drop for EncoderActivation {
    fn drop(&mut self) {
        // 释放异步 MFT 的事件队列和设备资源，包括协商失败的半初始化实例。
        unsafe {
            let _ = self.0.ShutdownObject();
        }
    }
}

/// Media Foundation 低延迟硬件视频编码器（支持 D3D11 GPU NV12 显存纹理零拷贝直入，以及 NV12/BGRA CPU 自动回退）。
pub struct MfHardwareEncoder {
    _activation: EncoderActivation,
    mft: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    input_credits: usize,
    feed: Option<mf_callbacks::Events>,
    wake: Option<Arc<EncoderWake>>,
    inflight: InFlight<Arc<Surface>>,
    last_output: Option<u64>,
    rate_control: bool,
    gop_configured: bool,
    max_bitrate_configured: bool,
    output_provides_samples: Option<bool>,
    output_sample_cache: Option<IMFSample>,
    stream: EncoderStream,
    _dxgi_mgr: Option<IMFDXGIDeviceManager>,
    d3d_device_raw: usize,
    codec: WinCodecKind,
    color_space: WinColorSpace,
    verify_next_idr_sps: bool,
    visible_w: u32,
    visible_h: u32,
    coded_w: u32,
    coded_h: u32,
    fps: u32,
    bitrate_bps: u32,
    is_hardware: bool,
    force_idr: AtomicBool,
    nv12_scratch: Vec<u8>,
}

unsafe fn apply_color_metadata(mt: &IMFMediaType, color: WinColorSpace) {
    match color {
        WinColorSpace::Hdr10PqBt2020 => {
            let _ = mt.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT2020.0 as u32);
            let _ = mt.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_2084.0 as u32);
            let _ = mt.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT2020_10.0 as u32);
            let _ = mt.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
        }
        WinColorSpace::SdrBt709 => {
            let _ = mt.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
            let _ = mt.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
            let _ = mt.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
            let _ = mt.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
        }
    }
}

// Media Foundation 初始化于 COM MTA (`COINIT_MULTITHREADED`)，且由外部独占拥有或受 Mutex 互斥保护。
unsafe impl Send for MfHardwareEncoder {}

impl MfHardwareEncoder {
    pub fn new(
        codec: WinCodecKind,
        visible_w: u32,
        visible_h: u32,
        fps: u32,
        bitrate_bps: u32,
        d3d_device: Option<&ID3D11Device>,
    ) -> Result<Self, String> {
        Self::new_with_peak_bitrate(codec, visible_w, visible_h, fps, bitrate_bps, 0, d3d_device)
    }

    pub fn new_with_peak_bitrate(
        codec: WinCodecKind,
        visible_w: u32,
        visible_h: u32,
        fps: u32,
        bitrate_bps: u32,
        peak_bitrate_bps: u32,
        d3d_device: Option<&ID3D11Device>,
    ) -> Result<Self, String> {
        Self::new_with_spec(
            codec,
            WinColorSpace::SdrBt709,
            visible_w,
            visible_h,
            fps,
            bitrate_bps,
            peak_bitrate_bps,
            d3d_device,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_spec(
        codec: WinCodecKind,
        color_space: WinColorSpace,
        visible_w: u32,
        visible_h: u32,
        fps: u32,
        bitrate_bps: u32,
        peak_bitrate_bps: u32,
        d3d_device: Option<&ID3D11Device>,
    ) -> Result<Self, String> {
        if codec.is_444() {
            return Err("MFT 后端仅支持 4:2:0，4:4:4 需走 oneVPL 或 NVENC 后端".into());
        }
        Self::create(
            codec,
            color_space,
            visible_w,
            visible_h,
            fps,
            bitrate_bps,
            peak_bitrate_bps,
            d3d_device,
            true,
        )
        .or_else(|hw_err| {
            // 10-bit HDR10 严禁静默回退到无 P010/VUI 支持的软件编码器
            if codec.is_10bit() || color_space == WinColorSpace::Hdr10PqBt2020 {
                return Err(format!("10-bit HDR 硬件编码失败（禁止软编回退）: {hw_err}"));
            }
            Self::software_with_peak(codec, visible_w, visible_h, fps, bitrate_bps, peak_bitrate_bps)
                .map_err(|sw_err| format!("硬编码失败: {hw_err}，软件编码失败: {sw_err}"))
        })
    }

    #[allow(dead_code)]
    pub(crate) fn software(
        codec: WinCodecKind,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
    ) -> Result<Self, String> {
        Self::software_with_peak(codec, width, height, fps, bitrate, 0)
    }

    pub(crate) fn software_with_peak(
        codec: WinCodecKind,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        peak_bitrate_bps: u32,
    ) -> Result<Self, String> {
        if codec.is_10bit() || codec.is_444() {
            return Err("软件 MFT 不支持 10-bit 或 4:4:4 编码".into());
        }
        Self::create(
            codec,
            WinColorSpace::SdrBt709,
            width,
            height,
            fps,
            bitrate,
            peak_bitrate_bps,
            None,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn create(
        codec: WinCodecKind,
        color_space: WinColorSpace,
        visible_w: u32,
        visible_h: u32,
        fps: u32,
        bitrate_bps: u32,
        peak_bitrate_bps: u32,
        d3d_device: Option<&ID3D11Device>,
        is_hardware: bool,
    ) -> Result<Self, String> {
        ensure_mf_started()?;
        let coded_w = align16(visible_w);
        let coded_h = align16(visible_h);
        let fps = fps.clamp(15, 240);
        let bitrate_bps = bitrate_bps.clamp(500_000, MAX_ENCODER_BITRATE_BPS);
        let subtype = match codec {
            WinCodecKind::H264 => MFVideoFormat_H264,
            WinCodecKind::Hevc | WinCodecKind::Hevc10BitMain10 => MFVideoFormat_HEVC,
            WinCodecKind::Hevc8Bit444 | WinCodecKind::Hevc10Bit444 => {
                return Err("MFT 不支持 HEVC 4:4:4 RExt".into())
            }
        };

        let flags = if is_hardware {
            MFT_ENUM_FLAG_HARDWARE
        } else {
            MFT_ENUM_FLAG_SYNCMFT
        };
        let enum_activates = || {
            find_mft_activates(
                MFT_CATEGORY_VIDEO_ENCODER,
                flags.0 | MFT_ENUM_FLAG_SORTANDFILTER.0,
                None,
                Some(subtype),
            )
        };
        let activates = enum_activates();
        if activates.is_empty() {
            return Err("未找到匹配的视频编码器".into());
        }
        let mut last_err = String::from("激活编码器失败");
        let multi_hw = activates.len() > 1 && is_hardware && d3d_device.is_some();
        if multi_hw {
            for activate in activates {
                match Self::create_with_activate(
                    activate,
                    codec,
                    color_space,
                    subtype,
                    visible_w,
                    visible_h,
                    coded_w,
                    coded_h,
                    fps,
                    bitrate_bps,
                    peak_bitrate_bps,
                    d3d_device,
                    is_hardware,
                    true,
                ) {
                    Ok(enc) => return Ok(enc),
                    Err(e) => last_err = e,
                }
            }
            for activate in enum_activates() {
                match Self::create_with_activate(
                    activate,
                    codec,
                    color_space,
                    subtype,
                    visible_w,
                    visible_h,
                    coded_w,
                    coded_h,
                    fps,
                    bitrate_bps,
                    peak_bitrate_bps,
                    d3d_device,
                    is_hardware,
                    false,
                ) {
                    Ok(enc) => return Ok(enc),
                    Err(e) => last_err = e,
                }
            }
        } else {
            for activate in activates {
                match Self::create_with_activate(
                    activate,
                    codec,
                    color_space,
                    subtype,
                    visible_w,
                    visible_h,
                    coded_w,
                    coded_h,
                    fps,
                    bitrate_bps,
                    peak_bitrate_bps,
                    d3d_device,
                    is_hardware,
                    codec.is_10bit(),
                ) {
                    Ok(enc) => return Ok(enc),
                    Err(e) => last_err = e,
                }
            }
        }
        Err(last_err)
    }

    #[allow(clippy::too_many_arguments)]
    fn create_with_activate(
        activate: IMFActivate,
        codec: WinCodecKind,
        color_space: WinColorSpace,
        subtype: GUID,
        visible_w: u32,
        visible_h: u32,
        coded_w: u32,
        coded_h: u32,
        fps: u32,
        bitrate_bps: u32,
        peak_bitrate_bps: u32,
        d3d_device: Option<&ID3D11Device>,
        is_hardware: bool,
        require_zero_copy: bool,
    ) -> Result<Self, String> {
        let mft = unsafe { activate.ActivateObject::<IMFTransform>() }
            .map_err(|e| format!("激活编码器失败: {e}"))?;
        let activation = EncoderActivation(activate);
        // 异步硬件 MFT 默认锁定。必须先解锁，再绑定显卡和媒体类型。
        let events = unsafe {
            match mft.GetAttributes() {
                Ok(attrs) if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 => {
                    attrs
                        .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                        .map_err(|e| format!("解锁异步编码器失败: {e}"))?;
                    Some(
                        mft.cast::<IMFMediaEventGenerator>()
                            .map_err(|e| format!("获取编码器事件接口失败: {e}"))?,
                    )
                }
                _ => None,
            }
        };

        let rate_control;
        let gop_configured;
        let max_bitrate_configured;
        let mut dxgi_mgr: Option<IMFDXGIDeviceManager> = None;
        let mut d3d_device_raw: usize = 0;

        let gop_frames = fps.saturating_mul(GOP_SECONDS);
        // RD-055: 静态 MAX_BITRATE 与 VBV 按会话档位峰值上限预先留足，防止自动模式 18M*1.5=27M 锁死 ABR 爬升
        let auto_tier_peak = if fps > 60 { 90_000_000 } else { 37_500_000 };
        let requested_peak = if peak_bitrate_bps > 0 {
            peak_bitrate_bps
        } else {
            auto_tier_peak
        };
        let max_bitrate = ((u64::from(bitrate_bps) * 15) / 10)
            .max(u64::from(requested_peak))
            .min(u64::from(MAX_ENCODER_BITRATE_BPS)) as u32;
        let vbv_bytes = (max_bitrate / 8).clamp(256 * 1024, 32 * 1024 * 1024);
        let needs_hevc_high_tier = codec.is_hevc()
            && ((u64::from(coded_w) * u64::from(coded_h) > 2560 * 1440 && fps > 120)
                || max_bitrate > 120_000_000);

        unsafe {
            // 绑定共享 D3D11 Device Manager（硬件 MFT 走全 GPU 显存零拷贝路径，且保持 mgr 生命周期与编码器一致）
            if is_hardware {
                if let Some(dev) = d3d_device {
                    let mut reset_token = 0u32;
                    let mut mgr = None;
                    if MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr).is_ok() {
                        if let Some(mgr) = mgr {
                            if mgr.ResetDevice(dev, reset_token).is_ok() {
                                let unk_ptr = mgr.as_raw() as usize;
                                if mft
                                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, unk_ptr)
                                    .is_ok()
                                {
                                    d3d_device_raw = dev.as_raw() as usize;
                                    dxgi_mgr = Some(mgr);
                                }
                            }
                        }
                    }
                }
                if require_zero_copy && d3d_device_raw == 0 {
                    return Err("编码器未接受共享 D3D11 设备".into());
                }
            }

            if let Ok(attrs) = mft.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }

            let apply_codec_api = |mft: &IMFTransform| -> (bool, bool, bool) {
                let Ok(codec_api) =
                    mft.cast::<windows::Win32::Media::MediaFoundation::ICodecAPI>()
                else {
                    return (false, false, false);
                };
                let _ = codec_api.SetValue(&CODECAPI_AV_LOW_LATENCY_MODE, &VARIANT::from(true));
                let _ = codec_api
                    .SetValue(&CODECAPI_AV_ENC_COMMON_LOW_LATENCY, &VARIANT::from(true));
                let _ = codec_api.SetValue(
                    &CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED,
                    &VARIANT::from(LOW_LATENCY_QUALITY_VS_SPEED),
                );
                let _ = codec_api.SetValue(
                    &CODECAPI_AV_ENC_VIDEO_MAX_NUM_REF_FRAME,
                    &VARIANT::from(1u32),
                );
                let rc_mode_ok = [
                    eAVEncCommonRateControlMode_LowDelayVBR.0 as u32,
                    eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32,
                    eAVEncCommonRateControlMode_CBR.0 as u32,
                ]
                .into_iter()
                .any(|mode| {
                    codec_api
                        .SetValue(
                            &CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE,
                            &VARIANT::from(mode),
                        )
                        .is_ok()
                });
                let rc = rc_mode_ok
                    & codec_api
                        .SetValue(
                            &CODECAPI_AV_ENC_COMMON_MEAN_BITRATE,
                            &VARIANT::from(bitrate_bps),
                        )
                        .is_ok();
                let max_br_ok = codec_api
                    .SetValue(
                        &CODECAPI_AV_ENC_COMMON_MAX_BITRATE,
                        &VARIANT::from(max_bitrate),
                    )
                    .is_ok();
                let _ = codec_api.SetValue(
                    &CODECAPI_AV_ENC_COMMON_BUFFER_SIZE,
                    &VARIANT::from(vbv_bytes),
                );
                if needs_hevc_high_tier {
                    let _ = codec_api.SetValue(&CODECAPI_AV_ENC_H265_TIER, &VARIANT::from(1u32));
                }
                let _ = codec_api.SetValue(
                    &CODECAPI_AV_ENC_MPV_DEFAULT_BPICTURE_COUNT,
                    &VARIANT::from(0u32),
                );
                // Standard H.264/HEVC MFTs honor CODECAPI_AVEncMPVGOPSize; set both
                // MPVGOPSize and VideoMaxKeyframeDistance to prevent 60-frame default IDR bursts.
                let gop_ok = codec_api
                    .SetValue(&CODECAPI_AV_ENC_MPV_GOP_SIZE, &VARIANT::from(gop_frames))
                    .is_ok()
                    | codec_api
                        .SetValue(
                            &CODECAPI_AV_ENC_VIDEO_KEY_FRAME_DISTANCE,
                            &VARIANT::from(gop_frames),
                        )
                        .is_ok();
                (rc & gop_ok, gop_ok, max_br_ok)
            };

            // Pre-negotiation hint so drivers disable B-frames / lookahead before media-type negotiation.
            let _ = apply_codec_api(&mft);

            // 1. 设置输出媒体类型（H.264 / HEVC）
            let out_type: IMFMediaType =
                MFCreateMediaType().map_err(|e| format!("创建输出媒体类型失败: {e}"))?;
            out_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| format!("SetGUID major 失败: {e}"))?;
            out_type
                .SetGUID(&MF_MT_SUBTYPE, &subtype)
                .map_err(|e| format!("SetGUID subtype 失败: {e}"))?;
            out_type
                .SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)
                .map_err(|e| format!("SetUINT32 bitrate 失败: {e}"))?;
            out_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MF_VIDEO_INTERLACE_PROGRESSIVE)
                .map_err(|e| format!("SetUINT32 interlace 失败: {e}"))?;
            out_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(coded_w, coded_h))
                .map_err(|e| format!("SetUINT64 frame size 失败: {e}"))?;
            out_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1))
                .map_err(|e| format!("SetUINT64 fps 失败: {e}"))?;
            out_type
                .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))
                .map_err(|e| format!("SetUINT64 par 失败: {e}"))?;
            if codec == WinCodecKind::H264 {
                let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, E_AV_ENC_H264_VPROFILE_MAIN);
            } else if codec == WinCodecKind::Hevc || codec == WinCodecKind::Hevc10BitMain10 {
                let profile = if codec == WinCodecKind::Hevc10BitMain10 {
                    E_AV_ENC_H265_VPROFILE_MAIN_420_10
                } else {
                    E_AV_ENC_H265_VPROFILE_MAIN_420_8
                };
                out_type
                    .SetUINT32(&MF_MT_MPEG2_PROFILE, profile)
                    .map_err(|e| format!("SetUINT32 HEVC profile({profile}) 失败: {e}"))?;
                if needs_hevc_high_tier {
                    let level = if max_bitrate > 240_000_000 {
                        E_AV_ENC_H265_VLEVEL_6_2
                    } else {
                        E_AV_ENC_H265_VLEVEL_6_1
                    };
                    let _ = out_type.SetUINT32(&MF_MT_MPEG2_LEVEL, level);
                }
            }
            apply_color_metadata(&out_type, color_space);
            if let Err(err) = mft.SetOutputType(0, &out_type, 0) {
                if needs_hevc_high_tier {
                    // 部分驱动由内部自动选级，若显式 Level 6.1/6.2 被拒则退回自动 Level 重试
                    let _ = out_type.DeleteItem(&MF_MT_MPEG2_LEVEL);
                    mft.SetOutputType(0, &out_type, 0)
                        .map_err(|e| format!("SetOutputType 失败: {e}"))?;
                } else {
                    return Err(format!("SetOutputType 失败: {err}"));
                }
            }

            // 2. 设置输入媒体类型（16px 对齐 NV12 或 10-bit P010）
            let in_subtype = if codec == WinCodecKind::Hevc10BitMain10 {
                MFVideoFormat_P010
            } else {
                MFVideoFormat_NV12
            };
            let in_type: IMFMediaType =
                MFCreateMediaType().map_err(|e| format!("创建输入媒体类型失败: {e}"))?;
            in_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| format!("in SetGUID major 失败: {e}"))?;
            in_type
                .SetGUID(&MF_MT_SUBTYPE, &in_subtype)
                .map_err(|e| format!("in SetGUID subtype 失败: {e}"))?;
            in_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MF_VIDEO_INTERLACE_PROGRESSIVE)
                .map_err(|e| format!("in SetUINT32 interlace 失败: {e}"))?;
            in_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(coded_w, coded_h))
                .map_err(|e| format!("in SetUINT64 frame size 失败: {e}"))?;
            in_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1))
                .map_err(|e| format!("in SetUINT64 fps 失败: {e}"))?;
            in_type
                .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))
                .map_err(|e| format!("in SetUINT64 par 失败: {e}"))?;
            apply_color_metadata(&in_type, color_space);
            mft.SetInputType(0, &in_type, 0)
                .map_err(|e| format!("SetInputType({codec:?}) 失败: {e}"))?;

            // Re-apply ICodecAPI AFTER SetOutputType/SetInputType: NVENC/QSV/AMF MFTs
            // reset GOP size, max bitrate, and VBV buffer during SetOutputType.
            let (rc, gop_ok, max_br_ok) = apply_codec_api(&mft);
            rate_control = rc;
            gop_configured = gop_ok;
            max_bitrate_configured = max_br_ok;

            // Never confirm a profile silently clamped by an MFT.
            for negotiated in [mft.GetInputCurrentType(0), mft.GetOutputCurrentType(0)] {
                let mt = negotiated.map_err(|e| format!("回读编码类型失败: {e}"))?;
                let rate = mt
                    .GetUINT64(&MF_MT_FRAME_RATE)
                    .map_err(|e| format!("回读帧率失败: {e}"))?;
                let denominator = rate & 0xffff_ffff;
                if denominator == 0
                    || rate >> 32 != u64::from(fps) * denominator
                    || mt.GetUINT64(&MF_MT_FRAME_SIZE).ok() != Some(pack_u64(coded_w, coded_h))
                {
                    return Err("编码器未接受目标帧率或尺寸".into());
                }
            }
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .and_then(|_| mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0))
                .map_err(|e| format!("启动编码流失败: {e}"))?;
        }

        let mut stream = EncoderStream::default();
        unsafe {
            if let Ok(mt) = mft.GetOutputCurrentType(0) {
                if let Ok(size @ 1..=65536) = mt.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                    let mut header = vec![0; size as usize];
                    if mt
                        .GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None)
                        .is_ok()
                    {
                        stream.configure(codec, &header);
                    }
                }
            }
        }
        let nv12_len = (coded_w as usize) * (coded_h as usize) * 3 / 2;
        Ok(Self {
            _activation: activation,
            mft,
            events,
            input_credits: 0,
            feed: None,
            wake: None,
            inflight: InFlight::default(),
            last_output: None,
            rate_control,
            gop_configured,
            max_bitrate_configured,
            output_provides_samples: None,
            output_sample_cache: None,
            stream,
            _dxgi_mgr: dxgi_mgr,
            d3d_device_raw,
            codec,
            color_space,
            verify_next_idr_sps: codec.is_10bit() || color_space == WinColorSpace::Hdr10PqBt2020,
            visible_w,
            visible_h,
            coded_w,
            coded_h,
            fps,
            bitrate_bps,
            is_hardware,
            force_idr: AtomicBool::new(true),
            nv12_scratch: if codec.is_10bit() {
                Vec::new()
            } else {
                vec![0u8; nv12_len]
            },
        })
    }

    pub fn is_hardware(&self) -> bool {
        self.is_hardware
    }

    pub fn supports_d3d11_zero_copy(&self) -> bool {
        self.is_hardware && self.d3d_device_raw != 0
    }

    pub fn matches_d3d_device(&self, dev: &ID3D11Device) -> bool {
        self.d3d_device_raw != 0 && self.d3d_device_raw == (dev.as_raw() as usize)
    }

    pub fn visible_dimensions(&self) -> (u32, u32) {
        (self.visible_w, self.visible_h)
    }

    pub fn request_keyframe(&self) {
        self.force_idr.store(true, Ordering::Release);
    }

    /// 零重建动态热更新 Media Foundation 硬件编码器平均码率（由 Trendline ABR 闭环实时驱动）。
    /// 仅更新动态属性 `MeanBitRate`（不改非动态的 `BufferSize`/VBV，避免 Intel QSV/NVENC 触发硬件重初始化停顿）。
    pub fn set_bitrate(&mut self, bitrate_bps: u32) -> bool {
        let clamped = bitrate_bps.clamp(500_000, MAX_ENCODER_BITRATE_BPS);
        unsafe {
            let Ok(api) = self
                .mft
                .cast::<windows::Win32::Media::MediaFoundation::ICodecAPI>()
            else {
                return false;
            };
            api.SetValue(
                &CODECAPI_AV_ENC_COMMON_MEAN_BITRATE,
                &VARIANT::from(clamped),
            )
            .is_ok()
        }
    }

    pub(crate) fn in_flight(&self) -> usize {
        self.inflight.len()
    }

    pub(crate) fn has_reapable(&self) -> bool {
        self.inflight.has_reapable()
    }

    pub(crate) fn arm(&mut self, wake: Arc<EncoderWake>) {
        self.feed = self
            .events
            .as_ref()
            .and_then(|events| mf_callbacks::Events::begin(events, wake.clone()).ok());
        self.wake = Some(wake);
    }

    pub(crate) fn needs_poll(&self) -> bool {
        self.events.is_some() && self.feed.is_none()
    }
    pub(crate) fn can_submit(&self) -> bool {
        (!self.is_async() || self.input_credits > 0) && self.inflight.has_space()
    }
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.inflight.deadline()
    }
    pub(crate) fn rate_control_configured(&self) -> bool {
        self.rate_control
    }
    pub(crate) fn gop_configured(&self) -> bool {
        self.gop_configured
    }
    pub(crate) fn max_bitrate_configured(&self) -> bool {
        self.max_bitrate_configured
    }

    /// An untrackable DXGI sample cannot safely re-enter the texture pool.
    pub(crate) fn encode_surface(
        &mut self,
        surface: Arc<Surface>,
        pts_us: u64,
    ) -> Result<Vec<EncodedPacket>, String> {
        if !self.supports_d3d11_zero_copy() || !self.matches_d3d_device(surface.device()) {
            return Err("编码器与采集设备不一致".into());
        }
        let wake = self.wake.as_ref().ok_or("异步事件尚未初始化")?;
        unsafe {
            let buf: IMFMediaBuffer =
                MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &surface.texture, 0, false)
                    .map_err(|e| format!("创建 DXGI 样本失败: {e}"))?;
            let fallback_len = if self.codec.is_10bit() {
                self.coded_w.saturating_mul(self.coded_h).saturating_mul(3)
            } else {
                self.coded_w.saturating_mul(self.coded_h) * 3 / 2
            };
            let len = buf
                .cast::<IMF2DBuffer>()
                .ok()
                .and_then(|b| b.GetContiguousLength().ok())
                .unwrap_or(fallback_len);
            buf.SetCurrentLength(len)
                .map_err(|e| format!("设置 DXGI 缓冲区长度失败: {e}"))?;
            let tracked =
                MFCreateTrackedSample().map_err(|e| format!("创建可追踪样本失败: {e}"))?;
            let sample: IMFSample = tracked
                .cast()
                .map_err(|e| format!("获取样本接口失败: {e}"))?;
            sample
                .AddBuffer(&buf)
                .map_err(|e| format!("添加编码缓冲失败: {e}"))?;
            let ticket = Ticket::new(Some(surface));
            mf_callbacks::track(&tracked, &buf, ticket.clone(), wake)
                .map_err(|e| format!("无法追踪编码器输入: {e}"))?;
            self.submit(&sample, pts_us, ticket)
        }
    }

    pub fn encode_nv12(&mut self, nv12: &[u8], pts_us: u64) -> Result<Vec<EncodedPacket>, String> {
        let sample = unsafe {
            create_sample_from_slice(
                nv12,
                (pts_us * 10) as i64,
                (10_000_000u64 / self.fps as u64) as i64,
            )?
        };
        self.submit(&sample, pts_us, Ticket::new(None))
    }

    pub(crate) fn is_async(&self) -> bool {
        self.events.is_some()
    }

    // 逐个消费异步事件。每次 NeedInput 只允许一次输入，每次 HaveOutput 只取一次输出。
    // 禁止阻塞在 GetEvent，桌面静止时也需收取最后一帧，且要能及时退订。
    pub(crate) fn poll(&mut self) -> Result<Vec<EncodedPacket>, String> {
        let mut ready = Vec::new();
        self.reap()?;
        let Some(events) = self.events.clone() else {
            return Ok(ready);
        };
        for _ in 0..64 {
            let event = if let Some(feed) = &self.feed {
                let Some(event) = feed
                    .take(&events)
                    .map_err(|e| format!("接收异步编码事件失败: {e}"))?
                else {
                    break;
                };
                event
            } else {
                match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                    Ok(e) => e,
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                    Err(e) => return Err(format!("读取编码器事件失败: {e}")),
                }
            };
            let kind = unsafe {
                event
                    .GetStatus()
                    .and_then(|hr| hr.ok())
                    .and_then(|_| event.GetType())
                    .map_err(|e| format!("异步编码器事件失败: {e}"))?
            };
            if kind == METransformNeedInput.0 as u32 {
                self.input_credits = self.input_credits.saturating_add(1);
            } else if kind == METransformHaveOutput.0 as u32 {
                unsafe {
                    self.drain_encoded_outputs(&mut ready)?;
                }
            } else if kind == MEError.0 as u32 {
                let st = unsafe { event.GetStatus() };
                return Err(format!("异步编码器报告错误 (status={st:?})"));
            }
        }
        self.reap()?;
        Ok(ready)
    }

    fn reap(&mut self) -> Result<(), String> {
        self.inflight.reap(|surface| surface.poll_gpu_complete())
    }

    fn submit(
        &mut self,
        sample: &IMFSample,
        pts_us: u64,
        ticket: Arc<Ticket<Arc<Surface>>>,
    ) -> Result<Vec<EncodedPacket>, String> {
        let mut ready = Vec::new();
        if !self.can_submit() {
            return Err("编码输入尚未就绪".into());
        }
        unsafe {
            sample
                .SetSampleTime((pts_us * 10) as i64)
                .and_then(|_| sample.SetSampleDuration(10_000_000 / i64::from(self.fps)))
                .map_err(|e| format!("写入编码时间戳失败: {e}"))?;
            if self.force_idr.swap(false, Ordering::AcqRel) {
                if let Ok(api) = self
                    .mft
                    .cast::<windows::Win32::Media::MediaFoundation::ICodecAPI>()
                {
                    let _ =
                        api.SetValue(&CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME, &VARIANT::from(1u32));
                }
            }
            self.mft
                .ProcessInput(0, sample, 0)
                .map_err(|e| format!("编码器 ProcessInput 失败: {e}"))?;
            self.inflight.submit(Instant::now(), pts_us, ticket)?;
            if self.is_async() {
                self.input_credits -= 1;
            } else {
                self.drain_encoded_outputs(&mut ready)?;
            }
        }
        Ok(ready)
    }

    /// 编码单帧 BGRA 图像并立即拉取就绪的 Annex-B 输出包（CPU 回退路径）。
    pub fn encode_bgra(
        &mut self,
        bgra: &[u8],
        src_w: u32,
        src_h: u32,
        src_stride: u32,
        pts_us: u64,
    ) -> Result<Vec<EncodedPacket>, String> {
        bgra_to_nv12_bt709(
            bgra,
            src_w,
            src_h,
            src_stride,
            &mut self.nv12_scratch,
            self.coded_w,
            self.coded_h,
        );
        let nv12 = std::mem::take(&mut self.nv12_scratch);
        let res = self.encode_nv12(&nv12, pts_us);
        self.nv12_scratch = nv12;
        res
    }

    unsafe fn renegotiate_output_type(&mut self) -> Result<(), String> {
        let expected_subtype = if self.codec.is_hevc() {
            MFVideoFormat_HEVC
        } else {
            MFVideoFormat_H264
        };
        let expected_profile = match self.codec {
            WinCodecKind::H264 => Some(E_AV_ENC_H264_VPROFILE_MAIN),
            WinCodecKind::Hevc => Some(E_AV_ENC_H265_VPROFILE_MAIN_420_8),
            WinCodecKind::Hevc10BitMain10 => Some(E_AV_ENC_H265_VPROFILE_MAIN_420_10),
            _ => None,
        };
        let expected_size = pack_u64(self.coded_w, self.coded_h);
        let mut fallback: Option<IMFMediaType> = None;
        let mut exact: Option<IMFMediaType> = None;
        for idx in 0..32u32 {
            let Ok(mt) = self.mft.GetOutputAvailableType(0, idx) else {
                break;
            };
            if mt.GetGUID(&MF_MT_SUBTYPE).ok() != Some(expected_subtype) {
                continue;
            }
            if let Some(want_prof) = expected_profile {
                if mt.GetUINT32(&MF_MT_MPEG2_PROFILE).ok() == Some(want_prof) {
                    exact = Some(mt);
                    break;
                }
            }
            if fallback.is_none() {
                fallback = Some(mt);
            }
        }
        let mt = exact
            .or(fallback)
            .ok_or("流变化后未找到匹配的输出媒体类型")?;
        if let Ok(size) = mt.GetUINT64(&MF_MT_FRAME_SIZE) {
            if size != expected_size {
                return Err("流变化后编码输出尺寸与目标不一致".into());
            }
        }
        // 流变化后强制保留目标 Profile 与全部 BT.2020 PQ VUI 属性，绝不静默回退到 8-bit Main 或丢弃 VUI
        if let Some(want_prof) = expected_profile {
            let _ = mt.SetUINT32(&MF_MT_MPEG2_PROFILE, want_prof);
        }
        let _ = mt.SetUINT32(&MF_MT_AVG_BITRATE, self.bitrate_bps);
        let _ = mt.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(self.fps, 1));
        apply_color_metadata(&mt, self.color_space);
        self.mft
            .SetOutputType(0, &mt, 0)
            .map_err(|e| format!("流变化后 SetOutputType 失败: {e}"))?;
        let current = self.mft.GetOutputCurrentType(0).unwrap_or(mt);
        if self.codec == WinCodecKind::Hevc10BitMain10 {
            if let Ok(actual_prof) = current.GetUINT32(&MF_MT_MPEG2_PROFILE) {
                if actual_prof != E_AV_ENC_H265_VPROFILE_MAIN_420_10 {
                    return Err(format!(
                        "流变化后 Main10 Profile 被降级为 {actual_prof}"
                    ));
                }
            }
        }
        if let Ok(size @ 1..=65536) = current.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
            let mut header = vec![0u8; size as usize];
            if current
                .GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None)
                .is_ok()
            {
                self.stream.configure(self.codec, &header);
            }
        }
        if self.codec.is_10bit() || self.color_space == WinColorSpace::Hdr10PqBt2020 {
            self.verify_next_idr_sps = true;
        }
        self.output_provides_samples = None;
        self.output_sample_cache = None;
        Ok(())
    }

    unsafe fn drain_encoded_outputs(&mut self, out: &mut Vec<EncodedPacket>) -> Result<(), String> {
        let mut stream_changes = 0u32;
        for _ in 0..64 {
            let provides_samples = match self.output_provides_samples {
                Some(v) => v,
                None => {
                    let stream_info: MFT_OUTPUT_STREAM_INFO = self
                        .mft
                        .GetOutputStreamInfo(0)
                        .map_err(|e| format!("GetOutputStreamInfo 失败: {e}"))?;
                    let provides =
                        (stream_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
                    if !provides {
                        let alloc_size = stream_info.cbSize.max(512 * 1024);
                        self.output_sample_cache = Some(create_empty_sample(alloc_size)?);
                    }
                    self.output_provides_samples = Some(provides);
                    provides
                }
            };

            let sample_opt = if provides_samples {
                None
            } else {
                let sample = self
                    .output_sample_cache
                    .take()
                    .ok_or("输出样本缓存丢失")?;
                if let Ok(buf) = sample.GetBufferByIndex(0) {
                    let _ = buf.SetCurrentLength(0);
                }
                Some(sample)
            };
            let mut out_buf = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(sample_opt),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            };
            let mut status = 0u32;
            let hr = self
                .mft
                .ProcessOutput(0, std::slice::from_mut(&mut out_buf), &mut status);

            let taken_sample = std::mem::ManuallyDrop::into_inner(out_buf.pSample);
            let _taken_events = std::mem::ManuallyDrop::into_inner(out_buf.pEvents);

            let extracted = match hr {
                Ok(()) => {
                    let bytes_and_pts = if let Some(ref sample) = taken_sample {
                        extract_sample_bytes(sample).map(|bytes| (bytes, sample.GetSampleTime()))
                    } else {
                        None
                    };
                    if !provides_samples {
                        self.output_sample_cache = taken_sample;
                    }
                    Ok(bytes_and_pts)
                }
                Err(e) => {
                    if !provides_samples {
                        self.output_sample_cache = taken_sample;
                    }
                    Err(e)
                }
            };

            match extracted {
                Ok(Some((bytes, sample_time))) => {
                    if !bytes.is_empty() {
                        if let Some((is_idr, bytes)) = self.stream.packet(self.codec, bytes)? {
                            let pts = sample_time
                                .as_ref()
                                .ok()
                                .copied()
                                .filter(|t| *t >= 0 && *t % 10 == 0)
                                .map(|t| t as u64 / 10)
                                .ok_or_else(|| {
                                    format!("编码器未保留输入时间戳 (raw={sample_time:?})")
                                })?;
                            if self.last_output.is_some_and(|last| pts <= last) {
                                return Err(format!(
                                    "编码器输出顺序异常 (pts={pts}, last={:?})",
                                    self.last_output
                                ));
                            }
                            self.inflight
                                .picture(pts)
                                .map_err(|e| format!("{e} (out_pts={pts})"))?;
                            self.last_output = Some(pts);
                            if is_idr && self.verify_next_idr_sps && self.codec.is_hevc() {
                                let sps = parse_hevc_sps_from_annex_b(&bytes)
                                    .ok_or("HEVC 首帧 IDR 缺少可解析 SPS")?;
                                if !sps.matches_target(self.codec, self.color_space) {
                                    return Err(format!(
                                        "HEVC SPS/VUI 与协商配置不符: 期望 ({:?}, {:?}), 实测 {:?}",
                                        self.codec, self.color_space, sps
                                    ));
                                }
                                self.verify_next_idr_sps = false;
                            }
                            out.push(EncodedPacket {
                                capture_gen: 0,
                                is_idr,
                                pts_us: pts,
                                codec: self.codec,
                                coded_width: self.coded_w as u16,
                                coded_height: self.coded_h as u16,
                                visible_width: self.visible_w as u16,
                                visible_height: self.visible_h as u16,
                                annex_b: Bytes::from(bytes),
                            });
                        }
                    }
                }
                Ok(None) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE && stream_changes < 2 => {
                    stream_changes += 1;
                    self.renegotiate_output_type()?;
                    if self.is_async() {
                        return Ok(());
                    }
                    continue;
                }
                Err(e) => {
                    return Err(format!(
                        "编码器 ProcessOutput 失败: {e} (hr=0x{:08x}, status=0x{status:08x})",
                        e.code().0 as u32
                    ))
                }
            }
            if self.is_async() {
                return Ok(());
            }
        }
        Err("编码器未结束同步输出".into())
    }
}

impl VideoEncoderBackend for MfHardwareEncoder {
    fn input_format(&self) -> GpuInputFormat {
        if self.codec == WinCodecKind::Hevc10BitMain10 {
            GpuInputFormat::P010
        } else {
            GpuInputFormat::Nv12
        }
    }

    fn config_status(&self) -> EncoderConfigStatus {
        EncoderConfigStatus {
            rate_control_configured: self.rate_control_configured(),
            gop_configured: self.gop_configured(),
            max_bitrate_configured: self.max_bitrate_configured(),
        }
    }

    fn is_hardware(&self) -> bool {
        self.is_hardware()
    }

    fn supports_d3d11_zero_copy(&self) -> bool {
        self.supports_d3d11_zero_copy()
    }

    fn arm(&mut self, wake: Arc<EncoderWake>) {
        MfHardwareEncoder::arm(self, wake);
    }

    fn can_submit(&self) -> bool {
        MfHardwareEncoder::can_submit(self)
    }

    fn in_flight(&self) -> usize {
        MfHardwareEncoder::in_flight(self)
    }

    fn has_reapable(&self) -> bool {
        MfHardwareEncoder::has_reapable(self)
    }

    fn needs_poll(&self) -> bool {
        MfHardwareEncoder::needs_poll(self)
    }

    fn deadline(&self) -> Option<Instant> {
        MfHardwareEncoder::deadline(self)
    }

    fn request_keyframe(&mut self) {
        MfHardwareEncoder::request_keyframe(self);
    }

    fn set_bitrate(&mut self, bitrate_bps: u32) -> bool {
        MfHardwareEncoder::set_bitrate(self, bitrate_bps)
    }

    fn encode_surface(
        &mut self,
        surface: Arc<Surface>,
        pts_us: u64,
    ) -> Result<Vec<EncodedPacket>, String> {
        MfHardwareEncoder::encode_surface(self, surface, pts_us)
    }

    fn encode_cpu(
        &mut self,
        frame: CpuFrameView<'_>,
        pts_us: u64,
    ) -> Result<Vec<EncodedPacket>, String> {
        if self.codec.is_10bit() {
            return Err("10-bit 编码器仅支持 D3D11 零拷贝 P010 输入".into());
        }
        match frame {
            CpuFrameView::Nv12 { data, .. } => self.encode_nv12(data, pts_us),
            CpuFrameView::Bgra {
                data,
                width,
                height,
                stride,
            } => self.encode_bgra(data, width, height, stride as u32, pts_us),
        }
    }

    fn poll(&mut self) -> Result<Vec<EncodedPacket>, String> {
        MfHardwareEncoder::poll(self)
    }
}

/// Media Foundation 低延迟硬件视频解码器（Annex-B H.264/HEVC -> NV12/BGRA 渲染帧）。
pub struct MfHardwareDecoder {
    mft: IMFTransform,
    codec: WinCodecKind,
    width: u32,
    height: u32,
    output_is_nv12: bool,
}

// Media Foundation 运行于 COM MTA，且解码器始终置于 `Mutex<Option<MfHardwareDecoder>>` 内串行访问。
unsafe impl Send for MfHardwareDecoder {}

impl MfHardwareDecoder {
    pub fn new(codec: WinCodecKind, width: u32, height: u32) -> Result<Self, String> {
        ensure_mf_started()?;
        let in_sub = match codec {
            WinCodecKind::H264 => MFVideoFormat_H264,
            WinCodecKind::Hevc => MFVideoFormat_HEVC,
            WinCodecKind::Hevc10BitMain10
            | WinCodecKind::Hevc8Bit444
            | WinCodecKind::Hevc10Bit444 => {
                return Err("阶段 2A Windows 控制端仅启用 8-bit 4:2:0 硬解".into());
            }
        };
        let (mft, _hw) = activate_video_mft(MFT_CATEGORY_VIDEO_DECODER, Some(in_sub), None)?;

        unsafe {
            if let Ok(attrs) = mft.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            if let Ok(codec_api) = mft.cast::<windows::Win32::Media::MediaFoundation::ICodecAPI>() {
                let _ = codec_api.SetValue(&CODECAPI_AV_LOW_LATENCY_MODE, &VARIANT::from(true));
            }
            let in_type = MFCreateMediaType().map_err(|e| format!("创建解码输入类型失败: {e}"))?;
            in_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| format!("dec in major 失败: {e}"))?;
            in_type
                .SetGUID(&MF_MT_SUBTYPE, &in_sub)
                .map_err(|e| format!("dec in sub 失败: {e}"))?;
            in_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width.max(16), height.max(16)))
                .map_err(|e| format!("dec in size 失败: {e}"))?;
            mft.SetInputType(0, &in_type, 0)
                .map_err(|e| format!("解码器 SetInputType 失败: {e}"))?;
        }

        let mut dec = Self {
            mft,
            codec,
            width: width.max(16),
            height: height.max(16),
            output_is_nv12: true,
        };
        dec.select_best_output_type()?;
        unsafe {
            let _ = dec
                .mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = dec
                .mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
        Ok(dec)
    }

    pub fn codec(&self) -> WinCodecKind {
        self.codec
    }

    pub fn flush(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }

    fn select_best_output_type(&mut self) -> Result<(), String> {
        unsafe {
            // 优先 NV12（全硬件解码普遍输出 NV12），其次 RGB32
            for target_sub in [MFVideoFormat_NV12, MFVideoFormat_RGB32] {
                let mut idx = 0u32;
                while let Ok(mt) = self.mft.GetOutputAvailableType(0, idx) {
                    idx += 1;
                    if let Ok(sub) = mt.GetGUID(&MF_MT_SUBTYPE) {
                        if sub == target_sub && self.mft.SetOutputType(0, &mt, 0).is_ok() {
                            if let Ok(sz) = mt.GetUINT64(&MF_MT_FRAME_SIZE) {
                                let w = (sz >> 32) as u32;
                                let h = (sz & 0xFFFF_FFFF) as u32;
                                if w > 0 && h > 0 {
                                    self.width = w;
                                    self.height = h;
                                }
                            }
                            self.output_is_nv12 = target_sub == MFVideoFormat_NV12;
                            return Ok(());
                        }
                    }
                }
            }
        }
        Err("解码器无法协商 NV12 或 RGB32 输出格式".into())
    }

    pub fn decode_annex_b(
        &mut self,
        annex_b: &[u8],
        pts_us: u64,
        visible_w: u32,
        visible_h: u32,
    ) -> Result<Vec<DecodedBgraFrame>, String> {
        unsafe {
            let sample = create_sample_from_slice(annex_b, (pts_us * 10) as i64, 166_666)?;
            self.mft
                .ProcessInput(0, &sample, 0)
                .map_err(|e| format!("解码器 ProcessInput 失败: {e}"))?;

            let mut frames = Vec::new();
            loop {
                let stream_info: MFT_OUTPUT_STREAM_INFO = self
                    .mft
                    .GetOutputStreamInfo(0)
                    .map_err(|e| format!("dec GetOutputStreamInfo 失败: {e}"))?;
                let provides =
                    (stream_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
                let alloc_size = stream_info
                    .cbSize
                    .max(self.width * self.height * 4)
                    .max(64 * 1024);

                let sample_opt = if provides {
                    None
                } else {
                    Some(create_empty_sample(alloc_size)?)
                };
                let mut out_buf = MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(sample_opt),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                };
                let mut status = 0u32;
                let hr = self
                    .mft
                    .ProcessOutput(0, std::slice::from_mut(&mut out_buf), &mut status);

                let taken_sample = std::mem::ManuallyDrop::into_inner(out_buf.pSample);
                let _taken_events = std::mem::ManuallyDrop::into_inner(out_buf.pEvents);

                match hr {
                    Ok(()) => {
                        if let Some(sample) = taken_sample {
                            if let Some(raw) = extract_sample_bytes(&sample) {
                                let out_w = visible_w.clamp(1, self.width);
                                let out_h = visible_h.clamp(1, self.height);
                                // 硬件解码 NV12 零 CPU 转换直通 D3D11 VideoProcessor GPU 硬件渲染（省去 4K CPU 逐点循环！）
                                let format = if self.output_is_nv12 {
                                    DecodedPixelFormat::Nv12 {
                                        coded_width: self.width,
                                        coded_height: self.height,
                                        data: raw,
                                    }
                                } else {
                                    DecodedPixelFormat::Bgra {
                                        stride: out_w * 4,
                                        data: crop_bgra(&raw, self.width, out_w, out_h),
                                    }
                                };
                                frames.push(DecodedBgraFrame {
                                    width: out_w,
                                    height: out_h,
                                    format,
                                });
                            }
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        self.select_best_output_type()?;
                        continue;
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                    Err(e) => return Err(format!("解码器 ProcessOutput 失败: {e}")),
                }
            }
            Ok(frames)
        }
    }
}

unsafe fn create_empty_sample(capacity: u32) -> Result<IMFSample, String> {
    let sample = MFCreateSample().map_err(|e| format!("MFCreateSample 失败: {e}"))?;
    let buf: IMFMediaBuffer =
        MFCreateMemoryBuffer(capacity).map_err(|e| format!("MFCreateMemoryBuffer 失败: {e}"))?;
    sample
        .AddBuffer(&buf)
        .map_err(|e| format!("AddBuffer 失败: {e}"))?;
    Ok(sample)
}

unsafe fn create_sample_from_slice(
    data: &[u8],
    pts_100ns: i64,
    dur_100ns: i64,
) -> Result<IMFSample, String> {
    let sample = MFCreateSample().map_err(|e| format!("MFCreateSample 失败: {e}"))?;
    let buf: IMFMediaBuffer = MFCreateMemoryBuffer(data.len() as u32)
        .map_err(|e| format!("MFCreateMemoryBuffer 失败: {e}"))?;
    let mut dst_ptr = ptr::null_mut();
    buf.Lock(&mut dst_ptr, None, None)
        .map_err(|e| format!("MediaBuffer Lock 失败: {e}"))?;
    ptr::copy_nonoverlapping(data.as_ptr(), dst_ptr, data.len());
    buf.Unlock()
        .map_err(|e| format!("MediaBuffer Unlock 失败: {e}"))?;
    buf.SetCurrentLength(data.len() as u32)
        .map_err(|e| format!("SetCurrentLength 失败: {e}"))?;
    sample
        .AddBuffer(&buf)
        .map_err(|e| format!("AddBuffer 失败: {e}"))?;
    let _ = sample.SetSampleTime(pts_100ns);
    let _ = sample.SetSampleDuration(dur_100ns);
    Ok(sample)
}

unsafe fn extract_sample_bytes(sample: &IMFSample) -> Option<Vec<u8>> {
    let buf = sample.ConvertToContiguousBuffer().ok()?;
    let mut ptr_raw = ptr::null_mut();
    let mut cur_len = 0u32;
    buf.Lock(&mut ptr_raw, None, Some(&mut cur_len)).ok()?;
    let out = if ptr_raw.is_null() || cur_len == 0 {
        Vec::new()
    } else {
        std::slice::from_raw_parts(ptr_raw, cur_len as usize).to_vec()
    };
    let _ = buf.Unlock();
    Some(out)
}

/// BT.709 Video-Range BGRA -> 16px 对齐 NV12 转换（边缘像素复制填充防编码绿边）。
fn bgra_to_nv12_bt709(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    src_stride: u32,
    dst: &mut [u8],
    coded_w: u32,
    coded_h: u32,
) {
    let cw = coded_w as usize;
    let ch = coded_h as usize;
    let sw = src_w.max(1) as usize;
    let sh = src_h.max(1) as usize;
    let stride = src_stride as usize;
    let y_plane_size = cw * ch;

    for y in 0..ch {
        let sy = y.min(sh - 1);
        let row_off = sy * stride;
        let y_row = y * cw;
        for x in 0..cw {
            let sx = x.min(sw - 1);
            let p = row_off + sx * 4;
            let (b, g, r) = if p + 2 < bgra.len() {
                (bgra[p] as i32, bgra[p + 1] as i32, bgra[p + 2] as i32)
            } else {
                (0, 0, 0)
            };
            let yv = ((47 * r + 157 * g + 16 * b + 128) >> 8) + 16;
            dst[y_row + x] = yv.clamp(16, 235) as u8;
        }
    }

    for y in (0..ch).step_by(2) {
        let sy = y.min(sh - 1);
        let row_off = sy * stride;
        let uv_row = y_plane_size + (y / 2) * cw;
        for x in (0..cw).step_by(2) {
            let sx = x.min(sw - 1);
            let p = row_off + sx * 4;
            let (b, g, r) = if p + 2 < bgra.len() {
                (bgra[p] as i32, bgra[p + 1] as i32, bgra[p + 2] as i32)
            } else {
                (0, 0, 0)
            };
            let u = ((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128;
            dst[uv_row + x] = u.clamp(16, 240) as u8;
            dst[uv_row + x + 1] = v.clamp(16, 240) as u8;
        }
    }
}

pub fn nv12_to_bgra_bt709(
    nv12: &[u8],
    coded_w: u32,
    coded_h: u32,
    out_w: u32,
    out_h: u32,
) -> Vec<u8> {
    let cw = coded_w as usize;
    let ch = coded_h as usize;
    let ow = out_w as usize;
    let oh = out_h as usize;
    let uv_base = cw * ch;
    let mut bgra = vec![0u8; ow * oh * 4];

    for y in 0..oh {
        let y_off = y * cw;
        let uv_off = uv_base + (y / 2) * cw;
        let dst_row = y * ow * 4;
        for x in 0..ow {
            let yv = nv12.get(y_off + x).copied().unwrap_or(16) as i32 - 16;
            let uv_idx = uv_off + (x & !1);
            let u = nv12.get(uv_idx).copied().unwrap_or(128) as i32 - 128;
            let v = nv12.get(uv_idx + 1).copied().unwrap_or(128) as i32 - 128;

            let c = 298 * yv;
            let r = ((c + 459 * v + 128) >> 8).clamp(0, 255) as u8;
            let g = ((c - 55 * u - 136 * v + 128) >> 8).clamp(0, 255) as u8;
            let b = ((c + 541 * u + 128) >> 8).clamp(0, 255) as u8;

            let p = dst_row + x * 4;
            bgra[p] = b;
            bgra[p + 1] = g;
            bgra[p + 2] = r;
            bgra[p + 3] = 255;
        }
    }
    bgra
}

fn crop_bgra(src: &[u8], src_w: u32, out_w: u32, out_h: u32) -> Vec<u8> {
    let sw = src_w as usize * 4;
    let ow = out_w as usize * 4;
    let oh = out_h as usize;
    let mut out = vec![0u8; ow * oh];
    for y in 0..oh {
        let s_off = y * sw;
        let d_off = y * ow;
        if s_off + ow <= src.len() {
            out[d_off..d_off + ow].copy_from_slice(&src[s_off..s_off + ow]);
        }
    }
    out
}

#[cfg(test)]
mod hw_diag_tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Multithread, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    };

    fn list_annexb_nalus(data: &[u8]) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut i = 0usize;
        let mut cur_start = None;
        while i + 2 < data.len() {
            let sc_len = if data[i] == 0 && data[i + 1] == 0 {
                if i + 3 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                    Some(4)
                } else if data[i + 2] == 1 {
                    Some(3)
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(l) = sc_len {
                if let Some(s) = cur_start {
                    out.push((s, i - s));
                }
                i += l;
                cur_start = Some(i);
            } else {
                i += 1;
            }
        }
        if let Some(s) = cur_start {
            if s < data.len() {
                out.push((s, data.len() - s));
            }
        }
        out
    }

    #[test]
    #[ignore]
    fn h264_hw_synthetic_4k_probe() {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA,
            D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};

        let mut dev_opt = None;
        let mut ctx_opt = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut dev_opt),
                None,
                Some(&mut ctx_opt),
            )
            .expect("D3D11CreateDevice");
        }
        let dev = dev_opt.unwrap();
        let _ctx = ctx_opt.unwrap();
        if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        let mut enc = MfHardwareEncoder::new(
            WinCodecKind::H264,
            3840,
            2160,
            60,
            20_000_000,
            Some(&dev),
        )
        .expect("MfHardwareEncoder H264");
        println!(
            "H264_ENC hw={} zc={} async={} rc={} gop={} max_br={}",
            enc.is_hardware(),
            enc.supports_d3d11_zero_copy(),
            enc.is_async(),
            enc.rate_control_configured(),
            enc.gop_configured(),
            enc.max_bitrate_configured()
        );
        let wake = Arc::new(EncoderWake::new().expect("EncoderWake"));
        enc.arm(wake.clone());

        let w = 3840usize;
        let h = 2160usize;
        let probe_secs: u64 = std::env::var("NNREMOTE_PROBE_SECONDS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let target_frames: usize = if probe_secs > 0 {
            (probe_secs as usize) * 60
        } else {
            6
        };
        let use_zc = enc.supports_d3d11_zero_copy();
        let mut zc_surfaces: Vec<Arc<Surface>> = Vec::new();
        let mut nv12 = vec![128u8; w * h * 3 / 2];
        if use_zc {
            // 预制 8 张不同合成滑动条纹的 NV12 D3D11 纹理（零桌面隐私），走真实零拷贝 encode_surface 路径
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w as u32,
                Height: h as u32,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            for i in 0..8usize {
                let bar_x = (i * 440) % (w - 320);
                nv12[..w * h].fill(40);
                for y in 0..h {
                    let row = y * w;
                    nv12[row + bar_x..row + bar_x + 320].fill(210);
                }
                let init = D3D11_SUBRESOURCE_DATA {
                    pSysMem: nv12.as_ptr().cast(),
                    SysMemPitch: w as u32,
                    SysMemSlicePitch: 0,
                };
                let mut tex = None;
                let ok = unsafe { dev.CreateTexture2D(&desc, Some(&init), Some(&mut tex)) };
                if let Ok(()) = ok {
                    let s = Surface::allocate(&dev, &desc).expect("Surface::allocate");
                    if let Some(src_tex) = tex {
                        unsafe {
                            let c = dev.GetImmediateContext().unwrap();
                            c.CopyResource(&s.texture, &src_tex);
                            s.mark_gpu_work(&c);
                            c.Flush();
                        }
                    }
                    zc_surfaces.push(s);
                }
            }
            println!("ZC_SURFACES={}", zc_surfaces.len());
        }

        let stream_path = std::env::var("NNREMOTE_STREAM_H264_FILE").ok();
        let mut stream_file = stream_path
            .as_ref()
            .map(|p| std::io::BufWriter::new(std::fs::File::create(p).expect("create stream")));

        let mut packets_saved: Vec<EncodedPacket> = Vec::new();
        let mut produced = 0usize;
        let mut idr_count = 0usize;
        let mut total_bytes = 0u64;
        let mut submitted = 0usize;
        let start = Instant::now();
        let max_wait_secs = if probe_secs > 0 { probe_secs + 10 } else { 10 };

        let mut record_pkt = |p: EncodedPacket,
                              produced: &mut usize,
                              idr_count: &mut usize,
                              total_bytes: &mut u64| {
            use std::io::Write;
            if p.is_idr {
                *idr_count += 1;
            }
            *total_bytes += p.annex_b.len() as u64;
            if let Some(ref mut f) = stream_file {
                let len = (p.annex_b.len() as u32).to_be_bytes();
                f.write_all(&len).expect("write len");
                f.write_all(&p.annex_b).expect("write payload");
            }
            if packets_saved.len() < 6 {
                packets_saved.push(p);
            }
            *produced += 1;
        };

        while produced < target_frames && start.elapsed().as_secs() < max_wait_secs {
            if let Ok(ready) = enc.poll() {
                for p in ready {
                    record_pkt(p, &mut produced, &mut idr_count, &mut total_bytes);
                }
            }
            if produced >= target_frames {
                break;
            }
            let next_due = start + std::time::Duration::from_nanos((submitted as u64) * 16_666_667);
            let due = if probe_secs > 0 {
                Instant::now() >= next_due
            } else {
                true
            };
            if submitted < target_frames + 8 && due && enc.can_submit() {
                let pts_us = ((submitted as u64) * 1_000_000) / 60;
                let res = if zc_surfaces.len() == 8 {
                    let s = zc_surfaces[submitted % 8].clone();
                    enc.encode_surface(s, pts_us)
                } else {
                    let bar_x = (submitted * 160) % (w - 160);
                    nv12[..w * h].fill(40);
                    for y in 0..h {
                        let row = y * w;
                        nv12[row + bar_x..row + bar_x + 160].fill(210);
                    }
                    enc.encode_nv12(&nv12, pts_us)
                };
                if let Ok(ready) = res {
                    for p in ready {
                        record_pkt(p, &mut produced, &mut idr_count, &mut total_bytes);
                    }
                }
                submitted += 1;
            } else if probe_secs > 0 {
                let wait_until = if !due {
                    next_due
                } else {
                    Instant::now() + std::time::Duration::from_millis(2)
                };
                wake.wait(Some(wait_until));
            } else {
                wake.wait(Some(Instant::now() + std::time::Duration::from_millis(2)));
            }
        }
        let _ = record_pkt;
        if let Some(mut f) = stream_file {
            use std::io::Write;
            let _ = f.flush();
        }
        let elapsed_s = start.elapsed().as_secs_f64();
        println!(
            "GATE_SUMMARY zc={} submitted={} produced={} idrs={} bytes={} elapsed_s={:.3} fps={:.2}",
            zc_surfaces.len() == 8,
            submitted,
            produced,
            idr_count,
            total_bytes,
            elapsed_s,
            (produced as f64) / elapsed_s.max(0.001)
        );
        let dump_dir = std::env::var("NNREMOTE_DUMP_H264_DIR").ok();
        for (idx, p) in packets_saved.iter().enumerate() {
            let nalus = list_annexb_nalus(&p.annex_b);
            let desc: Vec<String> = nalus
                .iter()
                .map(|&(s, l)| {
                    let b0 = p.annex_b[s];
                    let nri = (b0 >> 5) & 3;
                    let ty = b0 & 31;
                    let hex: String = p.annex_b[s..s + l.min(12)]
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect();
                    format!("(ty={ty},nri={nri},len={l},h={hex})")
                })
                .collect();
            println!(
                "PKT[{idx}] idr={} pts={} len={} nalus=[{}]",
                p.is_idr,
                p.pts_us,
                p.annex_b.len(),
                desc.join(", ")
            );
            if let Some(ref dir) = dump_dir {
                let _ = std::fs::create_dir_all(dir);
                let _ = std::fs::write(format!("{dir}/f{idx}.h264"), &p.annex_b);
            }
        }
        assert!(produced >= target_frames.min(4), "expected packets, got {produced}");
    }

    #[test]
    #[ignore]
    fn hdr_shader_and_main10_4k_probe() {
        use crate::hdr_shader::{verify_gpu_conversion_readback, HdrConvertMode};

        let _com = ComApartment::enter().expect("COM");
        ensure_mf_started().expect("MFStartup");
        let (dev, ctx) = crate::capture::create_d3d11_device().expect("D3D11");

        // 1. 验证全部 6 种离线编译 cs_5_0 / RTV 色彩转换管线 GPU 回读码值合规性
        for mode in [
            HdrConvertMode::ScrgbToP010,
            HdrConvertMode::ScrgbToY410,
            HdrConvertMode::ScrgbToAbgr10PqRgb { swap_rb: false },
            HdrConvertMode::ScrgbToSdrNv12,
            HdrConvertMode::ScrgbToSdrAyuv,
            HdrConvertMode::BgraToAyuv,
        ] {
            let res = verify_gpu_conversion_readback(&dev, &ctx, mode);
            println!("SHADER_CHECK mode={mode:?} res={res:?}");
            assert!(res.is_ok(), "shader check failed for {mode:?}: {res:?}");
        }

        // 2. 验证 4K HEVC Main10 + BT.2020 ST.2084 PQ 硬件编码探针与真实 SPS/VUI
        let hdr_fps = probe_hevc_main10_hdr_hardware_encoder();
        println!("MAIN10_HDR_PROBE max_fps_hdr10={hdr_fps:?}");

        // 3. 如环境变量指定路径，输出 30 帧 4K60 合成 HDR10 Main10 码流供 macOS M5 真机解码校验
        let dump_file = std::env::var("NNREMOTE_STREAM_MAIN10_FILE").ok();
        let (_, bind_flags) = crate::hdr_shader::HdrShaderPipeline::choose_path_and_bind_flags(
            &dev,
            HdrConvertMode::ScrgbToP010,
        )
        .expect("P010 bind flags");
        let target_fps = hdr_fps.unwrap_or(60);
        let mut enc = MfHardwareEncoder::new_with_spec(
            WinCodecKind::Hevc10BitMain10,
            WinColorSpace::Hdr10PqBt2020,
            3840,
            2160,
            target_fps,
            30_000_000,
            if target_fps > 60 { 180_000_000 } else { 75_000_000 },
            Some(&dev),
        )
        .expect("MfHardwareEncoder Main10");
        println!(
            "MAIN10_ENC hw={} zc={} async={} rc={} gop={} max_br={}",
            enc.is_hardware(),
            enc.supports_d3d11_zero_copy(),
            enc.is_async(),
            enc.rate_control_configured(),
            enc.gop_configured(),
            enc.max_bitrate_configured()
        );
        let wake = Arc::new(EncoderWake::new().expect("EncoderWake"));
        enc.arm(wake.clone());

        // 用离线 cs_5_0 把一张合成 4K scRGB HDR 色块（黑/1000-nit 白/红/蓝）转成真实 P010 纹理
        let hdr_pipe = crate::hdr_shader::HdrShaderPipeline::new(&dev).expect("HdrShaderPipeline");
        let (path_mode, _) = crate::hdr_shader::HdrShaderPipeline::choose_path_and_bind_flags(
            &dev,
            HdrConvertMode::ScrgbToP010,
        )
        .expect("path");
        let src_desc = windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC {
            Width: 3840,
            Height: 2160,
            MipLevels: 1,
            ArraySize: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE_DEFAULT,
            BindFlags: windows::Win32::Graphics::Direct3D11::D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        // 4K RGBA16F: 1000-nit (12.5 -> 0x4A40 in f16) on right half, 0.0 on left half
        let mut fp16 = vec![0u16; 3840 * 2160 * 4];
        for y in 0..2160usize {
            let row = y * 3840 * 4;
            for x in 1920..3840usize {
                let p = row + x * 4;
                fp16[p] = 0x4A40; // 12.5 (1000 nits)
                fp16[p + 1] = if y < 1080 { 0x4A40 } else { 0x0000 };
                fp16[p + 2] = if y < 1080 { 0x4A40 } else { 0x0000 };
                fp16[p + 3] = 0x3C00; // 1.0
            }
        }
        let sub = windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA {
            pSysMem: fp16.as_ptr().cast(),
            SysMemPitch: 3840 * 8,
            SysMemSlicePitch: 0,
        };
        let mut src_tex = None;
        unsafe { dev.CreateTexture2D(&src_desc, Some(&sub), Some(&mut src_tex)) }.expect("src tex");
        let src_tex = src_tex.unwrap();

        let p010_desc = windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC {
            Width: 3840,
            Height: 2160,
            MipLevels: 1,
            ArraySize: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_P010,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE_DEFAULT,
            BindFlags: bind_flags,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let p010_surf = Surface::allocate(&dev, &p010_desc).expect("P010 Surface");
        let views = crate::hdr_shader::HdrShaderPipeline::create_output_views(
            &dev,
            &p010_surf.texture,
            HdrConvertMode::ScrgbToP010,
            path_mode,
        )
        .expect("P010 views");
        let t_cs = Instant::now();
        hdr_pipe
            .convert(&dev, &ctx, &src_tex, 3840, 2160, 3840, 2160, 203.0, HdrConvertMode::ScrgbToP010, &views)
            .expect("4K cs_5_0 convert");
        p010_surf.mark_gpu_work(&ctx);
        unsafe { ctx.Flush() };
        let _ = p010_surf.finish();
        println!(
            "CS_4K_P010_MS={:.3} path={path_mode:?}",
            t_cs.elapsed().as_secs_f64() * 1000.0
        );

        let mut writer = dump_file
            .as_ref()
            .map(|p| std::io::BufWriter::new(std::fs::File::create(p).expect("create dump")));
        let mut produced = 0usize;
        let mut submitted = 0usize;
        let start = Instant::now();
        let target_frames = 30usize;
        while produced < target_frames && start.elapsed() < Duration::from_secs(10) {
            for pkt in enc.poll().expect("poll") {
                if pkt.is_idr {
                    let sps = parse_hevc_sps_from_annex_b(&pkt.annex_b);
                    println!("MAIN10_IDR_SPS={sps:?} bytes={}", pkt.annex_b.len());
                }
                if let Some(ref mut f) = writer {
                    use std::io::Write;
                    f.write_all(&(pkt.annex_b.len() as u32).to_be_bytes()).unwrap();
                    f.write_all(&pkt.annex_b).unwrap();
                }
                produced += 1;
            }
            if submitted < target_frames + 4 && enc.can_submit() {
                let pts = ((submitted as u64) * 1_000_000) / u64::from(target_fps);
                for pkt in enc.encode_surface(p010_surf.clone(), pts).expect("encode") {
                    if pkt.is_idr {
                        let sps = parse_hevc_sps_from_annex_b(&pkt.annex_b);
                        println!("MAIN10_IDR_SPS={sps:?} bytes={}", pkt.annex_b.len());
                    }
                    if let Some(ref mut f) = writer {
                        use std::io::Write;
                        f.write_all(&(pkt.annex_b.len() as u32).to_be_bytes()).unwrap();
                        f.write_all(&pkt.annex_b).unwrap();
                    }
                    produced += 1;
                }
                submitted += 1;
            } else {
                wake.wait(Some(Instant::now() + Duration::from_millis(2)));
            }
        }
        println!("MAIN10_PRODUCED={produced}/{target_frames}");
        assert!(produced >= target_frames);
    }
}
