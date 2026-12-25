//! Windows Media Foundation 硬件低延迟视频编解码器（H.264 8-bit 必选底线 + HEVC 8-bit Main 按硬件试建协商）：
//! - 通过 `MFTEnumEx` 优先激活 GPU 硬件 MFT（`MFT_ENUM_FLAG_HARDWARE`），无硬编环境（如无 GPU 虚拟机）自动回落系统同步/异步 MFT；
//! - 编码器强制开启 `CODECAPI_AVLowLatencyMode` / `MF_LOW_LATENCY` 与 `0 B-Frame`，16px 对齐 NV12 输入，输出标准 Annex-B 码流；
//! - 解码器低延迟接收 Annex-B 访问单元，解码输出 NV12 并转换为 BGRA 帧交付 D3D11 SwapChain。

use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use bytes::Bytes;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFActivate, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaType, IMFSample,
    IMFTransform, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFStartup, MFTEnumEx, MFMediaType_Video,
    MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoFormat_RGB32,
    MFT_CATEGORY_VIDEO_DECODER, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_ASYNCMFT,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_INFO, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO,
    MFSTARTUP_NOSOCKET, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_LOW_LATENCY, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows_core::{GUID, Interface};

use crate::types::{DecodedBgraFrame, DecodedPixelFormat, EncodedPacket, WinCodecKind};

// CODECAPI GUID 常量（来自 Microsoft `codecapi.h` 标准定义）
const CODECAPI_AV_LOW_LATENCY_MODE: GUID =
    GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);
const CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE: GUID =
    GUID::from_u128(0x1c0608e9_370c_4710_8a58_cb6181c42423);
const CODECAPI_AV_ENC_COMMON_MEAN_BITRATE: GUID =
    GUID::from_u128(0xf7222374_2144_4815_b550_a37f8e12ee52);
const CODECAPI_AV_ENC_MPV_DEFAULT_BPICTURE_COUNT: GUID =
    GUID::from_u128(0x8d390aac_dc5c_4200_b57f_814d04babab2);
const CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME: GUID =
    GUID::from_u128(0x398c1b98_8353_475a_9ef2_8f265d260345);
const CODECAPI_AV_ENC_VIDEO_KEY_FRAME_DISTANCE: GUID =
    GUID::from_u128(0x2987123a_ba93_4704_b489_ec1e5f25292c);

const E_AV_ENC_COMMON_RATE_CONTROL_MODE_LOW_DELAY_VBR: u32 = 3;
const E_AV_ENC_H264_VPROFILE_MAIN: u32 = 77;
const MF_VIDEO_INTERLACE_PROGRESSIVE: u32 = 2;

static MF_INIT: OnceLock<bool> = OnceLock::new();

/// 全局幂等初始化 COM 与 Media Foundation 运行时。
pub fn ensure_mf_started() -> Result<(), String> {
    let ok = *MF_INIT.get_or_init(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_ok()
    });
    if ok {
        Ok(())
    } else {
        Err("MFStartup 初始化失败".into())
    }
}

/// 真实探测本机是否同时具备 HEVC 8-bit 硬件编码与解码 MFT（绝不空口声明）。
pub fn probe_hevc_hardware() -> bool {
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
    let has_dec = find_mft_activate(
        MFT_CATEGORY_VIDEO_DECODER,
        MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0,
        Some(MFVideoFormat_HEVC),
        None,
    )
    .is_some();
    has_enc && has_dec
}

fn pack_u64(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

fn align16(v: u32) -> u32 {
    let v = v.max(16);
    (v + 15) & !15
}

fn find_mft_activate(
    category: GUID,
    flags: i32,
    input_subtype: Option<GUID>,
    output_subtype: Option<GUID>,
) -> Option<IMFActivate> {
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
            return None;
        }
        let slice = std::slice::from_raw_parts_mut(activates_ptr, count as usize);
        let first = slice[0].take();
        for item in slice.iter_mut().skip(1) {
            drop(item.take());
        }
        CoTaskMemFree(Some(activates_ptr as *const _));
        first
    }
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
    let sw_flags = MFT_ENUM_FLAG_SYNCMFT.0
        | MFT_ENUM_FLAG_ASYNCMFT.0
        | MFT_ENUM_FLAG_SORTANDFILTER.0;
    let act = find_mft_activate(category, sw_flags, input_subtype, output_subtype)
        .ok_or_else(|| "未找到匹配的 Media Foundation 视频编解码器 MFT".to_string())?;
    let mft = unsafe { act.ActivateObject::<IMFTransform>() }
        .map_err(|e| format!("激活 MFT 失败: {e}"))?;
    Ok((mft, false))
}

/// Media Foundation 低延迟硬件视频编码器（支持 D3D11 GPU NV12 显存纹理零拷贝直入，以及 NV12/BGRA CPU 自动回退）。
pub struct MfHardwareEncoder {
    mft: IMFTransform,
    _dxgi_mgr: Option<IMFDXGIDeviceManager>,
    d3d_device_raw: usize,
    codec: WinCodecKind,
    visible_w: u32,
    visible_h: u32,
    coded_w: u32,
    coded_h: u32,
    fps: u32,
    is_hardware: bool,
    force_idr: AtomicBool,
    nv12_scratch: Vec<u8>,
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
        ensure_mf_started()?;
        let coded_w = align16(visible_w);
        let coded_h = align16(visible_h);
        let fps = fps.clamp(15, 120);
        let subtype = match codec {
            WinCodecKind::H264 => MFVideoFormat_H264,
            WinCodecKind::Hevc => MFVideoFormat_HEVC,
        };

        let (mft, is_hardware) =
            activate_video_mft(MFT_CATEGORY_VIDEO_ENCODER, None, Some(subtype))?;

        let mut dxgi_mgr: Option<IMFDXGIDeviceManager> = None;
        let mut d3d_device_raw: usize = 0;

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
            }

            if let Ok(attrs) = mft.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }

            // 配置低延迟、零 B 帧编码参数
            if let Ok(codec_api) = mft.cast::<windows::Win32::Media::MediaFoundation::ICodecAPI>() {
                let _ = codec_api.SetValue(&CODECAPI_AV_LOW_LATENCY_MODE, &VARIANT::from(true));
                let _ = codec_api.SetValue(
                    &CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE,
                    &VARIANT::from(E_AV_ENC_COMMON_RATE_CONTROL_MODE_LOW_DELAY_VBR),
                );
                let _ = codec_api.SetValue(
                    &CODECAPI_AV_ENC_COMMON_MEAN_BITRATE,
                    &VARIANT::from(bitrate_bps),
                );
                let _ = codec_api.SetValue(
                    &CODECAPI_AV_ENC_MPV_DEFAULT_BPICTURE_COUNT,
                    &VARIANT::from(0u32),
                );
                let _ = codec_api.SetValue(
                    &CODECAPI_AV_ENC_VIDEO_KEY_FRAME_DISTANCE,
                    &VARIANT::from(fps * 3),
                );
            }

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
            }
            mft.SetOutputType(0, &out_type, 0)
                .map_err(|e| format!("SetOutputType 失败: {e}"))?;

            // 2. 设置输入媒体类型（16px 对齐 NV12）
            let in_type: IMFMediaType =
                MFCreateMediaType().map_err(|e| format!("创建输入媒体类型失败: {e}"))?;
            in_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| format!("in SetGUID major 失败: {e}"))?;
            in_type
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                .map_err(|e| format!("in SetGUID NV12 失败: {e}"))?;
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
            mft.SetInputType(0, &in_type, 0)
                .map_err(|e| format!("SetInputType NV12 失败: {e}"))?;

            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }

        let nv12_len = (coded_w as usize) * (coded_h as usize) * 3 / 2;
        Ok(Self {
            mft,
            _dxgi_mgr: dxgi_mgr,
            d3d_device_raw,
            codec,
            visible_w,
            visible_h,
            coded_w,
            coded_h,
            fps,
            is_hardware,
            force_idr: AtomicBool::new(true),
            nv12_scratch: vec![0u8; nv12_len],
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
    pub fn set_bitrate(&mut self, bitrate_bps: u32) {
        let clamped = bitrate_bps.clamp(500_000, 40_000_000);
        unsafe {
            if let Ok(codec_api) =
                self.mft.cast::<windows::Win32::Media::MediaFoundation::ICodecAPI>()
            {
                let _ = codec_api.SetValue(
                    &CODECAPI_AV_ENC_COMMON_MEAN_BITRATE,
                    &VARIANT::from(clamped),
                );
            }
        }
    }

    /// 全 GPU 显存零拷贝直通编码：将 VRAM 中的 16px 对齐 NV12 `ID3D11Texture2D` 直接包装为 DXGI Surface Buffer 送入硬件编码器，
    /// 彻底消除 `CopyResource -> Map(READ) -> CPU Vec -> MFCreateMemoryBuffer -> PCIe 上传` 全链路开销！
    pub fn encode_d3d11_texture(
        &mut self,
        texture: &ID3D11Texture2D,
        pts_us: u64,
    ) -> Result<Vec<EncodedPacket>, String> {
        if !self.supports_d3d11_zero_copy() {
            return Err("当前编码器未绑定共享 D3D11 硬件设备".into());
        }
        unsafe {
            if self.force_idr.swap(false, Ordering::AcqRel) {
                if let Ok(codec_api) =
                    self.mft.cast::<windows::Win32::Media::MediaFoundation::ICodecAPI>()
                {
                    let _ = codec_api
                        .SetValue(&CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME, &VARIANT::from(1u32));
                }
            }

            let buf: IMFMediaBuffer =
                MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)
                    .map_err(|e| format!("MFCreateDXGISurfaceBuffer 失败: {e}"))?;
            let contiguous_len = buf
                .cast::<IMF2DBuffer>()
                .ok()
                .and_then(|b2d| b2d.GetContiguousLength().ok())
                .unwrap_or_else(|| self.coded_w.saturating_mul(self.coded_h) * 3 / 2);
            let _ = buf.SetCurrentLength(contiguous_len);

            let sample: IMFSample =
                MFCreateSample().map_err(|e| format!("MFCreateSample 失败: {e}"))?;
            sample
                .AddBuffer(&buf)
                .map_err(|e| format!("AddBuffer DXGI Surface 失败: {e}"))?;
            let _ = sample.SetSampleTime((pts_us * 10) as i64);
            let _ = sample.SetSampleDuration((10_000_000u64 / self.fps as u64) as i64);

            self.mft
                .ProcessInput(0, &sample, 0)
                .map_err(|e| format!("硬件编码器 DXGI Surface ProcessInput 失败: {e}"))?;

            self.drain_encoded_outputs(pts_us)
        }
    }

    /// 零 CPU 转换直入编码：直接接收由 GPU `ID3D11VideoProcessor` 转好的 16px 对齐 NV12 帧。
    pub fn encode_nv12(&mut self, nv12: &[u8], pts_us: u64) -> Result<Vec<EncodedPacket>, String> {
        unsafe {
            if self.force_idr.swap(false, Ordering::AcqRel) {
                if let Ok(codec_api) =
                    self.mft.cast::<windows::Win32::Media::MediaFoundation::ICodecAPI>()
                {
                    let _ = codec_api
                        .SetValue(&CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME, &VARIANT::from(1u32));
                }
            }

            let sample = create_sample_from_slice(
                nv12,
                (pts_us * 10) as i64,
                (10_000_000u64 / self.fps as u64) as i64,
            )?;
            self.mft
                .ProcessInput(0, &sample, 0)
                .map_err(|e| format!("编码器 ProcessInput 失败: {e}"))?;

            self.drain_encoded_outputs(pts_us)
        }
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

    unsafe fn drain_encoded_outputs(&self, fallback_pts_us: u64) -> Result<Vec<EncodedPacket>, String> {
        let mut out = Vec::new();
        let stream_info: MFT_OUTPUT_STREAM_INFO = self
            .mft
            .GetOutputStreamInfo(0)
            .map_err(|e| format!("GetOutputStreamInfo 失败: {e}"))?;
        let provides_samples = (stream_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
        let alloc_size = stream_info.cbSize.max(512 * 1024);

        loop {
            let sample_opt = if provides_samples {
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
                        if let Some(bytes) = extract_sample_bytes(&sample) {
                            if !bytes.is_empty() {
                                let pts = sample
                                    .GetSampleTime()
                                    .map(|t| (t.max(0) as u64) / 10)
                                    .unwrap_or(fallback_pts_us);
                                let is_idr = is_annex_b_idr(&bytes, self.codec);
                                out.push(EncodedPacket {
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
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => continue,
                Err(e) => return Err(format!("编码器 ProcessOutput 失败: {e}")),
            }
        }
        Ok(out)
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
            let _ = dec.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = dec.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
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
    buf.Unlock().map_err(|e| format!("MediaBuffer Unlock 失败: {e}"))?;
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

/// 扫描 Annex-B 起始码 (`00 00 01` / `00 00 00 01`) 判定是否包含 IDR 关键帧 NAL。
fn is_annex_b_idr(data: &[u8], codec: WinCodecKind) -> bool {
    let mut i = 0usize;
    while i + 4 < data.len() {
        let start_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 5 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };
        let nal_byte = data[i + start_len];
        match codec {
            WinCodecKind::H264 => {
                let nal_type = nal_byte & 0x1F;
                if nal_type == 5 || nal_type == 7 {
                    return true;
                }
            }
            WinCodecKind::Hevc => {
                let nal_type = (nal_byte >> 1) & 0x3F;
                if (19..=21).contains(&nal_type) || nal_type == 32 {
                    return true;
                }
            }
        }
        i += start_len + 1;
    }
    false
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
