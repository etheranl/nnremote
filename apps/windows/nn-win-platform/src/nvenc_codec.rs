//! NVIDIA NVENC（`nvEncodeAPI64.dll`）D3D11 零拷贝硬件 HEVC 编码后端（阶段 3B & §6.3 & RD-057）：
//! - 零外带 DLL：严格使用 `LoadLibraryExW("nvEncodeAPI64.dll", None, LOAD_LIBRARY_SEARCH_SYSTEM32)` 从受信任
//!   System32 加载驱动内置库，禁止扫描 CWD 或 PATH；
//! - 仅在 `DXGI_ADAPTER_DESC.VendorId == 0x10DE`（NVIDIA）的 D3D11 设备上启用，基于 NVENC API 12.0 ABI
//!   （兼容 R522+ 全系 Turing / Ampere / Ada / Blackwell 驱动）；
//! - 承接 `Hevc10BitMain10`（`P010` / `YUV420_10BIT`）、`Hevc8Bit444`（`AYUV` / `ARGB`）与
//!   `Hevc10Bit444`（**RD-057 前置分流 `ABGR10` 打包 10-bit PQ RGB 直入**，由 `scrgb_to_abgr10_pq_rgb_cs`
//!   跳过前置 YCbCr 矩阵直喂 NVENC 内部 RGB→10-bit 4:4:4 Video-Range YCbCr 转换）；
//! - 统一启用 `NV_ENC_PRESET_P1_GUID` + `NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY`、`NV_ENC_TIER_HEVC_HIGH`、
//!   `NV_ENC_LEVEL_HEVC_61`/`62` 与原生 `NV_ENC_CONFIG_HEVC_VUI_PARAMETERS`（`9/16/9` + `videoFullRangeFlag = 0`）；
//! - 首帧 IDR 经 `parse_hevc_sps_from_annex_b` 严格核验 profile / chroma / bit_depth / VUI，不符立即失败关闭。

use crate::capture_surface::Surface;
use crate::encoder_backend::{CpuFrameView, EncoderConfigStatus, GpuInputFormat, VideoEncoderBackend};
use crate::encoder_stream::{parse_hevc_sps_from_annex_b, EncoderStream};
use crate::types::{EncodedPacket, WinCodecKind, WinColorSpace};
use crate::video_wake::EncoderWake;

use bytes::Bytes;
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, DXGI_ADAPTER_DESC};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_core::{Interface, GUID, PCSTR, PCWSTR};

const NVIDIA_VENDOR_ID: u32 = 0x10DE;
const MAX_BITRATE_BPS: u32 = 500_000_000;
const MAX_REGISTERED_SURFACES: usize = 24;

// ---- NVIDIA NVENC API 12.0 constants & version macros ----
const NVENCAPI_MAJOR_VERSION: u32 = 12;
const NVENCAPI_MINOR_VERSION: u32 = 0;
const NVENCAPI_VERSION: u32 = NVENCAPI_MAJOR_VERSION | (NVENCAPI_MINOR_VERSION << 24);

const fn nvenc_struct_ver(ver: u32) -> u32 {
    NVENCAPI_VERSION | (ver << 16) | (0x7 << 28)
}

const NV_ENCODE_API_FUNCTION_LIST_VER: u32 = nvenc_struct_ver(2);
const NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER: u32 = nvenc_struct_ver(1);
const NV_ENC_CAPS_PARAM_VER: u32 = nvenc_struct_ver(1);
const NV_ENC_CONFIG_VER: u32 = nvenc_struct_ver(8) | (1 << 31);
const NV_ENC_PRESET_CONFIG_VER: u32 = nvenc_struct_ver(4) | (1 << 31);
const NV_ENC_INITIALIZE_PARAMS_VER: u32 = nvenc_struct_ver(5) | (1 << 31);
const NV_ENC_RECONFIGURE_PARAMS_VER: u32 = nvenc_struct_ver(1) | (1 << 31);
const NV_ENC_CREATE_BITSTREAM_BUFFER_VER: u32 = nvenc_struct_ver(1);
const NV_ENC_REGISTER_RESOURCE_VER: u32 = nvenc_struct_ver(3);
const NV_ENC_MAP_INPUT_RESOURCE_VER: u32 = nvenc_struct_ver(4);
const NV_ENC_PIC_PARAMS_VER: u32 = nvenc_struct_ver(4) | (1 << 31);
const NV_ENC_LOCK_BITSTREAM_VER: u32 = nvenc_struct_ver(1);

// ---- NVENC GUIDs (verbatim from nvEncodeAPI.h) ----
// {790CDC88-4522-4d7b-9425-BDA9975F7603}
const NV_ENC_CODEC_HEVC_GUID: GUID = GUID::from_values(
    0x790c_dc88,
    0x4522,
    0x4d7b,
    [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03],
);
// {FA4D2B6C-3A5B-411a-8018-0A3F5E3C9BE5}
const NV_ENC_HEVC_PROFILE_MAIN10_GUID: GUID = GUID::from_values(
    0xfa4d_2b6c,
    0x3a5b,
    0x411a,
    [0x80, 0x18, 0x0a, 0x3f, 0x5e, 0x3c, 0x9b, 0xe5],
);
// {51EC32B5-1B4C-453c-9CBD-B616BD621341}
const NV_ENC_HEVC_PROFILE_FREXT_GUID: GUID = GUID::from_values(
    0x51ec_32b5,
    0x1b4c,
    0x453c,
    [0x9c, 0xbd, 0xb6, 0x16, 0xbd, 0x62, 0x13, 0x41],
);
// {FC0A8D3E-45F8-4cf8-80C7-298871590EBF}
const NV_ENC_PRESET_P1_GUID: GUID = GUID::from_values(
    0xfc0a_8d3e,
    0x45f8,
    0x4cf8,
    [0x80, 0xc7, 0x29, 0x88, 0x71, 0x59, 0x0e, 0xbf],
);

// ---- NVENC enums ----
type NvEncStatus = u32;
const NV_ENC_SUCCESS: NvEncStatus = 0;
const NV_ENC_ERR_NEED_MORE_INPUT: NvEncStatus = 17;

const NV_ENC_DEVICE_TYPE_DIRECTX: u32 = 0;
const NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX: u32 = 0;
const NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY: u32 = 3;
const NV_ENC_PARAMS_RC_VBR: u32 = 2;

const NV_ENC_BUFFER_FORMAT_YUV420_10BIT: u32 = 0x0001_0000;
#[allow(dead_code)]
const NV_ENC_BUFFER_FORMAT_ARGB: u32 = 0x0100_0000;
const NV_ENC_BUFFER_FORMAT_AYUV: u32 = 0x0400_0000;
const NV_ENC_BUFFER_FORMAT_ABGR10: u32 = 0x2000_0000;

const NV_ENC_BUFFER_USAGE_INPUT_IMAGE: u32 = 0;

const NV_ENC_TIER_HEVC_HIGH: u32 = 1;
const NV_ENC_LEVEL_AUTOSELECT: u32 = 0;
const NV_ENC_LEVEL_HEVC_51: u32 = 153;
const NV_ENC_LEVEL_HEVC_61: u32 = 183;
const NV_ENC_LEVEL_HEVC_62: u32 = 186;

const NV_ENC_CAPS_SUPPORT_YUV444_ENCODE: u32 = 16;
const NV_ENC_CAPS_SUPPORT_10BIT_ENCODE: u32 = 21;

const NV_ENC_PIC_STRUCT_FRAME: u32 = 1;
const NV_ENC_PIC_TYPE_UNKNOWN: u32 = 4;
const NV_ENC_PIC_FLAG_FORCEIDR: u32 = 0x2;
const NV_ENC_PIC_FLAG_OUTPUT_SPSPPS: u32 = 0x4;

// ---- NVENC API 12.0 C ABI Structs (x86_64 Windows) ----
#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncOpenEncodeSessionExParams {
    version: u32,
    device_type: u32,
    device: *mut c_void,
    reserved: *mut c_void,
    api_version: u32,
    reserved1: [u32; 253],
    reserved2: [*mut c_void; 64],
}

impl Default for NvEncOpenEncodeSessionExParams {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncCapsParam {
    version: u32,
    caps_to_query: u32,
    reserved: [u32; 62],
}

impl Default for NvEncCapsParam {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvEncQp {
    qp_inter_p: u32,
    qp_inter_b: u32,
    qp_intra: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncRcParams {
    version: u32,
    rate_control_mode: u32,
    const_qp: NvEncQp,
    average_bit_rate: u32,
    max_bit_rate: u32,
    vbv_buffer_size: u32,
    vbv_initial_delay: u32,
    bitfields: u32,
    min_qp: NvEncQp,
    max_qp: NvEncQp,
    initial_rc_qp: NvEncQp,
    temporallayer_idx_mask: u32,
    temporal_layer_qp: [u8; 8],
    target_quality: u8,
    target_quality_lsb: u8,
    lookahead_depth: u16,
    low_delay_key_frame_scale: u8,
    y_dc_qp_index_offset: i8,
    u_dc_qp_index_offset: i8,
    v_dc_qp_index_offset: i8,
    qp_map_mode: u32,
    multi_pass: u32,
    alpha_layer_bitrate_ratio: u32,
    cb_qp_index_offset: i8,
    cr_qp_index_offset: i8,
    reserved2: u16,
    reserved: [u32; 4],
}

impl Default for NvEncRcParams {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvEncConfigHevcVuiParameters {
    overscan_info_present_flag: u32,
    overscan_info: u32,
    video_signal_type_present_flag: u32,
    video_format: u32,
    video_full_range_flag: u32,
    colour_description_present_flag: u32,
    colour_primaries: u32,
    transfer_characteristics: u32,
    colour_matrix: u32,
    chroma_sample_location_flag: u32,
    chroma_sample_location_top: u32,
    chroma_sample_location_bot: u32,
    bitstream_restriction_flag: u32,
    reserved: [u32; 15],
}

/// NVENC 12.0 `NV_ENC_CONFIG_HEVC` 精确内存布局（对照 nvEncodeAPI.h SDK 12.0 字段顺序）：
/// - `level` (0), `tier` (4), `minCUSize` (8), `maxCUSize` (12)
/// - `bitfields` (16): `useConstrainedIntraPred:1, disableDeblockAcrossSliceBoundary:1,
///   outputBufferingPeriodSEI:1, outputPictureTimingSEI:1, outputAUD:1, enableLTR:1,
///   disableSPSPPS:1, repeatSPSPPS:1, enableIntraRefresh:1, chromaFormatIDC:2,
///   pixelBitDepthMinus8:3, enableFillerDataInsertion:1, enableConstrainedEncoding:1,
///   enableAlphaLayerEncoding:1, reserved:15`
/// - `idrPeriod` (20), `intraRefreshPeriod` (24), `intraRefreshCnt` (28),
///   `maxNumRefFramesInDPB` (32), `ltrNumFrames` (36), `vpsId` (40), `spsId` (44), `ppsId` (48),
///   `sliceMode` (52), `sliceModeData` (56), `maxTemporalLayersMinus1` (60),
///   `hevcVUIParameters` (64..176, 28×u32 = 112 B),
///   `ltrTrustMode` (176), `useBFramesAsRef` (180), `numRefL0` (184), `numRefL1` (188),
///   `reserved1[214]` (192..1048), `reserved2[64]` (1048..1560).
#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncConfigHevc120 {
    level: u32,
    tier: u32,
    min_cu_size: u32,
    max_cu_size: u32,
    /// SDK 12.0 exact bitfield layout:
    /// bit 0: useConstrainedIntraPred
    /// bit 1: disableDeblockAcrossSliceBoundary
    /// bit 2: outputBufferingPeriodSEI
    /// bit 3: outputPictureTimingSEI
    /// bit 4: outputAUD
    /// bit 5: enableLTR
    /// bit 6: disableSPSPPS
    /// bit 7: repeatSPSPPS
    /// bit 8: enableIntraRefresh
    /// bits 9..=10: chromaFormatIDC (1=4:2:0, 3=4:4:4)
    /// bits 11..=13: pixelBitDepthMinus8 (0=8-bit, 2=10-bit)
    /// bit 14: enableFillerDataInsertion
    /// bit 15: enableConstrainedEncoding
    /// bit 16: enableAlphaLayerEncoding
    bitfields: u32,
    idr_period: u32,
    intra_refresh_period: u32,
    intra_refresh_cnt: u32,
    max_num_ref_frames_in_dpb: u32,
    ltr_num_frames: u32,
    vps_id: u32,
    sps_id: u32,
    pps_id: u32,
    slice_mode: u32,
    slice_mode_data: u32,
    max_temporal_layers_minus1: u32,
    hevc_vui_parameters: NvEncConfigHevcVuiParameters,
    ltr_trust_mode: u32,
    use_bframes_as_ref: u32,
    num_ref_l0: u32,
    num_ref_l1: u32,
    reserved1: [u32; 214],
    reserved2: [*mut c_void; 64],
}

impl Default for NvEncConfigHevc120 {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

impl NvEncConfigHevc120 {
    fn set_repeat_sps_pps(&mut self, enable: bool) {
        if enable {
            self.bitfields |= 1 << 7;
            self.bitfields &= !(1 << 6); // disableSPSPPS = 0
        } else {
            self.bitfields &= !(1 << 7);
        }
    }

    fn set_chroma_format_idc(&mut self, idc: u32) {
        self.bitfields = (self.bitfields & !(0x3 << 9)) | ((idc & 0x3) << 9);
    }

    fn set_pixel_bit_depth_minus8(&mut self, minus8: u32) {
        self.bitfields = (self.bitfields & !(0x7 << 11)) | ((minus8 & 0x7) << 11);
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
union NvEncCodecConfig {
    hevc_config: NvEncConfigHevc120,
    reserved: [u32; 320],
    _align_pad: [u64; 200],
}

impl Default for NvEncCodecConfig {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncConfig {
    version: u32,
    profile_guid: GUID,
    gop_length: u32,
    frame_interval_p: i32,
    mono_chrome_encoding: u32,
    frame_field_mode: u32,
    mv_precision: u32,
    rc_params: NvEncRcParams,
    encode_codec_config: NvEncCodecConfig,
    reserved: [u32; 278],
    reserved2: [*mut c_void; 64],
}

impl Default for NvEncConfig {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncPresetConfig {
    version: u32,
    preset_cfg: NvEncConfig,
    reserved1: [u32; 255],
    reserved2: [*mut c_void; 64],
}

impl Default for NvEncPresetConfig {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncInitializeParams {
    version: u32,
    encode_guid: GUID,
    preset_guid: GUID,
    encode_width: u32,
    encode_height: u32,
    dar_width: u32,
    dar_height: u32,
    frame_rate_num: u32,
    frame_rate_den: u32,
    enable_encode_async: u32,
    enable_ptd: u32,
    bitfields: u32,
    priv_data_size: u32,
    reserved_pad: u32,
    priv_data: *mut c_void,
    encode_config: *mut NvEncConfig,
    max_encode_width: u32,
    max_encode_height: u32,
    max_me_hint_counts_per_block: [u32; 2],
    tuning_info: u32,
    buffer_format: u32,
    num_state_buffers: u32,
    output_stats_level: u32,
    reserved: [u32; 284],
    reserved2: [*mut c_void; 64],
}

impl Default for NvEncInitializeParams {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncReconfigureParams {
    version: u32,
    re_init_encode_params: NvEncInitializeParams,
    bitfields: u32,
    reserved: u32,
}

impl Default for NvEncReconfigureParams {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncCreateBitstreamBuffer {
    version: u32,
    size: u32,
    memory_heap: u32,
    reserved: u32,
    bitstream_buffer: *mut c_void,
    bitstream_buffer_ptr: *mut c_void,
    reserved1: [u32; 58],
    reserved2: [*mut c_void; 64],
}

impl Default for NvEncCreateBitstreamBuffer {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncRegisterResource {
    version: u32,
    resource_type: u32,
    width: u32,
    height: u32,
    pitch: u32,
    sub_resource_index: u32,
    resource_to_register: *mut c_void,
    registered_resource: *mut c_void,
    buffer_format: u32,
    buffer_usage: u32,
    input_fence_point: *mut c_void,
    chroma_offset: [u32; 2],
    chroma_offset_in: [u32; 2],
    reserved1: [u32; 244],
    reserved2: [*mut c_void; 61],
}

impl Default for NvEncRegisterResource {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncMapInputResource {
    version: u32,
    sub_resource_index: u32,
    input_resource: *mut c_void,
    registered_resource: *mut c_void,
    mapped_resource: *mut c_void,
    mapped_buffer_fmt: u32,
    reserved1: [u32; 251],
    reserved2: [*mut c_void; 63],
}

impl Default for NvEncMapInputResource {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncPicParams {
    version: u32,
    input_width: u32,
    input_height: u32,
    input_pitch: u32,
    encode_pic_flags: u32,
    frame_idx: u32,
    input_time_stamp: u64,
    input_duration: u64,
    input_buffer: *mut c_void,
    output_bitstream: *mut c_void,
    completion_event: *mut c_void,
    buffer_fmt: u32,
    picture_struct: u32,
    picture_type: u32,
    codec_pic_params: [u32; 256],
    me_hint_counts_per_block: [u32; 2],
    me_external_hints: *mut c_void,
    reserved1: [u32; 6],
    reserved2: [*mut c_void; 2],
    qp_delta_map: *mut i8,
    qp_delta_map_size: u32,
    reserved_bit_fields: u32,
    me_hint_ref_pic_dist: [u16; 2],
    alpha_buffer: *mut c_void,
    me_external_sb_hints: *mut c_void,
    me_sb_hints_count: u32,
    state_buffer_idx: u32,
    output_recon_buffer: *mut c_void,
    reserved3: [u32; 284],
    reserved4: [*mut c_void; 57],
}

impl Default for NvEncPicParams {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvEncLockBitstream {
    version: u32,
    bitfields: u32,
    output_bitstream: *mut c_void,
    slice_offsets: *mut u32,
    frame_idx: u32,
    hw_encode_status: u32,
    num_slices: u32,
    bitstream_size_in_bytes: u32,
    output_time_stamp: u64,
    output_duration: u64,
    bitstream_buffer_ptr: *mut c_void,
    picture_type: u32,
    picture_struct: u32,
    frame_avg_qp: u32,
    frame_satd: u32,
    ltr_frame_idx: u32,
    ltr_frame_bitmap: u32,
    temporal_id: u32,
    intra_mb_count: u32,
    inter_mb_count: u32,
    average_mv_x: i32,
    average_mv_y: i32,
    alpha_layer_size_in_bytes: u32,
    output_stats_ptr_size: u32,
    reserved: [u32; 218],
    output_stats_ptr: *mut c_void,
    frame_idx_display: u32,
    reserved2: [*mut c_void; 63],
}

impl Default for NvEncLockBitstream {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

// ---- NV_ENCODE_API_FUNCTION_LIST (SDK 12.0 exact pointer slot table) ----
type FnOpenEncodeSessionEx =
    unsafe extern "system" fn(*mut NvEncOpenEncodeSessionExParams, *mut *mut c_void) -> NvEncStatus;
type FnGetEncodeCaps =
    unsafe extern "system" fn(*mut c_void, GUID, *mut NvEncCapsParam, *mut i32) -> NvEncStatus;
type FnGetEncodePresetConfigEx = unsafe extern "system" fn(
    *mut c_void,
    GUID,
    GUID,
    u32,
    *mut NvEncPresetConfig,
) -> NvEncStatus;
type FnInitializeEncoder =
    unsafe extern "system" fn(*mut c_void, *mut NvEncInitializeParams) -> NvEncStatus;
type FnCreateBitstreamBuffer =
    unsafe extern "system" fn(*mut c_void, *mut NvEncCreateBitstreamBuffer) -> NvEncStatus;
type FnDestroyBitstreamBuffer = unsafe extern "system" fn(*mut c_void, *mut c_void) -> NvEncStatus;
type FnEncodePicture = unsafe extern "system" fn(*mut c_void, *mut NvEncPicParams) -> NvEncStatus;
type FnLockBitstream =
    unsafe extern "system" fn(*mut c_void, *mut NvEncLockBitstream) -> NvEncStatus;
type FnUnlockBitstream = unsafe extern "system" fn(*mut c_void, *mut c_void) -> NvEncStatus;
type FnMapInputResource =
    unsafe extern "system" fn(*mut c_void, *mut NvEncMapInputResource) -> NvEncStatus;
type FnUnmapInputResource = unsafe extern "system" fn(*mut c_void, *mut c_void) -> NvEncStatus;
type FnDestroyEncoder = unsafe extern "system" fn(*mut c_void) -> NvEncStatus;
type FnRegisterResource =
    unsafe extern "system" fn(*mut c_void, *mut NvEncRegisterResource) -> NvEncStatus;
type FnUnregisterResource = unsafe extern "system" fn(*mut c_void, *mut c_void) -> NvEncStatus;
type FnReconfigureEncoder =
    unsafe extern "system" fn(*mut c_void, *mut NvEncReconfigureParams) -> NvEncStatus;

#[repr(C)]
struct NvEncodeApiFunctionList {
    version: u32,
    reserved: u32,
    nv_enc_open_encode_session: *mut c_void,             // 0
    nv_enc_get_encode_guid_count: *mut c_void,           // 1
    nv_enc_get_encode_profile_guid_count: *mut c_void,   // 2
    nv_enc_get_encode_profile_guids: *mut c_void,        // 3
    nv_enc_get_encode_guids: *mut c_void,                // 4
    nv_enc_get_input_format_count: *mut c_void,          // 5
    nv_enc_get_input_formats: *mut c_void,               // 6
    nv_enc_get_encode_caps: Option<FnGetEncodeCaps>,     // 7
    nv_enc_get_encode_preset_count: *mut c_void,         // 8
    nv_enc_get_encode_preset_guids: *mut c_void,         // 9
    nv_enc_get_encode_preset_config: *mut c_void,        // 10
    nv_enc_initialize_encoder: Option<FnInitializeEncoder>, // 11
    nv_enc_create_input_buffer: *mut c_void,             // 12
    nv_enc_destroy_input_buffer: *mut c_void,            // 13
    nv_enc_create_bitstream_buffer: Option<FnCreateBitstreamBuffer>, // 14
    nv_enc_destroy_bitstream_buffer: Option<FnDestroyBitstreamBuffer>, // 15
    nv_enc_encode_picture: Option<FnEncodePicture>,      // 16
    nv_enc_lock_bitstream: Option<FnLockBitstream>,      // 17
    nv_enc_unlock_bitstream: Option<FnUnlockBitstream>,  // 18
    nv_enc_lock_input_buffer: *mut c_void,               // 19
    nv_enc_unlock_input_buffer: *mut c_void,             // 20
    nv_enc_get_encode_stats: *mut c_void,                // 21
    nv_enc_get_sequence_params: *mut c_void,             // 22
    nv_enc_register_async_event: *mut c_void,            // 23
    nv_enc_unregister_async_event: *mut c_void,          // 24
    nv_enc_map_input_resource: Option<FnMapInputResource>, // 25
    nv_enc_unmap_input_resource: Option<FnUnmapInputResource>, // 26
    nv_enc_destroy_encoder: Option<FnDestroyEncoder>,    // 27
    nv_enc_invalidate_ref_frames: *mut c_void,           // 28
    nv_enc_open_encode_session_ex: Option<FnOpenEncodeSessionEx>, // 29
    nv_enc_register_resource: Option<FnRegisterResource>, // 30
    nv_enc_unregister_resource: Option<FnUnregisterResource>, // 31
    nv_enc_reconfigure_encoder: Option<FnReconfigureEncoder>, // 32
    reserved1: *mut c_void,                              // 33
    nv_enc_create_mv_buffer: *mut c_void,                // 34
    nv_enc_destroy_mv_buffer: *mut c_void,               // 35
    nv_enc_run_motion_estimation_only: *mut c_void,      // 36
    nv_enc_get_last_error_string: *mut c_void,           // 37
    nv_enc_set_io_cuda_streams: *mut c_void,             // 38
    nv_enc_get_encode_preset_config_ex: Option<FnGetEncodePresetConfigEx>, // 39
    nv_enc_get_sequence_param_ex: *mut c_void,           // 40
    nv_enc_restore_encoder_state: *mut c_void,           // 41
    nv_enc_lookahead_picture: *mut c_void,               // 42
    reserved2: [*mut c_void; 275],
}

impl Default for NvEncodeApiFunctionList {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

type FnNvEncodeApiGetMaxSupportedVersion = unsafe extern "system" fn(*mut u32) -> NvEncStatus;
type FnNvEncodeApiCreateInstance =
    unsafe extern "system" fn(*mut NvEncodeApiFunctionList) -> NvEncStatus;

struct NvencLibrary {
    module: HMODULE,
    fns: Box<NvEncodeApiFunctionList>,
}

impl Drop for NvencLibrary {
    fn drop(&mut self) {
        if !self.module.is_invalid() {
            unsafe {
                let _ = FreeLibrary(self.module);
            }
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

unsafe fn load_sym<T>(module: HMODULE, name: &[u8]) -> Result<T, String> {
    let addr = GetProcAddress(module, PCSTR(name.as_ptr()));
    let Some(f) = addr else {
        let label = std::str::from_utf8(&name[..name.len().saturating_sub(1)]).unwrap_or("?");
        return Err(format!("nvEncodeAPI64.dll 缺少导出符号 {label}"));
    };
    Ok(std::mem::transmute_copy(&f))
}

impl NvencLibrary {
    fn load() -> Result<Self, String> {
        // 严格限定 System32 加载，防止 DLL 劫持
        let name_w = to_wide_null("nvEncodeAPI64.dll");
        let module = unsafe {
            LoadLibraryExW(
                PCWSTR(name_w.as_ptr()),
                None,
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        }
        .map_err(|e| format!("System32 未找到 nvEncodeAPI64.dll: {e}"))?;

        let get_max_ver: FnNvEncodeApiGetMaxSupportedVersion =
            unsafe { load_sym(module, b"NvEncodeAPIGetMaxSupportedVersion\0") }?;
        let create_instance: FnNvEncodeApiCreateInstance =
            unsafe { load_sym(module, b"NvEncodeAPICreateInstance\0") }?;

        let mut max_ver = 0u32;
        let st_ver = unsafe { get_max_ver(&mut max_ver) };
        if st_ver != NV_ENC_SUCCESS {
            unsafe {
                let _ = FreeLibrary(module);
            }
            return Err(format!("NvEncodeAPIGetMaxSupportedVersion 失败 ({st_ver})"));
        }
        let drv_major = max_ver >> 4;
        let drv_minor = max_ver & 0xF;
        if (drv_major, drv_minor) < (NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION) {
            unsafe {
                let _ = FreeLibrary(module);
            }
            return Err(format!(
                "NVIDIA 驱动 NVENC 版本过旧 ({drv_major}.{drv_minor} < {NVENCAPI_MAJOR_VERSION}.{NVENCAPI_MINOR_VERSION})"
            ));
        }

        let mut fns = Box::new(NvEncodeApiFunctionList {
            version: NV_ENCODE_API_FUNCTION_LIST_VER,
            ..Default::default()
        });
        let st_inst = unsafe { create_instance(&mut *fns) };
        if st_inst != NV_ENC_SUCCESS {
            unsafe {
                let _ = FreeLibrary(module);
            }
            return Err(format!("NvEncodeAPICreateInstance 失败 ({st_inst})"));
        }

        Ok(Self { module, fns })
    }
}

fn adapter_desc_for_device(dev: &ID3D11Device) -> Result<DXGI_ADAPTER_DESC, String> {
    let dxgi_dev: IDXGIDevice = dev
        .cast()
        .map_err(|e| format!("QueryInterface IDXGIDevice 失败: {e}"))?;
    let adapter = unsafe { dxgi_dev.GetAdapter() }
        .map_err(|e| format!("IDXGIDevice::GetAdapter 失败: {e}"))?;
    unsafe { adapter.GetDesc() }.map_err(|e| format!("IDXGIAdapter::GetDesc 失败: {e}"))
}

pub(crate) fn is_nvidia_d3d11_device(dev: &ID3D11Device) -> bool {
    adapter_desc_for_device(dev).is_ok_and(|d| d.VendorId == NVIDIA_VENDOR_ID)
}

pub(crate) fn default_adapter_is_nvidia() -> bool {
    crate::capture::create_d3d11_device()
        .map(|(dev, _)| is_nvidia_d3d11_device(&dev))
        .unwrap_or(false)
}

fn align16(v: u32) -> u32 {
    (v.max(16) + 15) & !15
}

struct RegisteredSurfaceEntry {
    reg_handle: *mut c_void,
    weak_surface: Weak<Surface>,
}

/// NVIDIA NVENC D3D11 零拷贝硬件编码器（支持 Main10 HDR10、`AYUV` 8-bit 4:4:4 与 RD-057 `ABGR10` 10-bit PQ RGB 4:4:4）。
pub(crate) struct NvencHardwareEncoder {
    lib: NvencLibrary,
    encoder: *mut c_void,
    bitstream_buf: *mut c_void,
    init_params: Box<NvEncInitializeParams>,
    enc_config: Box<NvEncConfig>,
    codec: WinCodecKind,
    color_space: WinColorSpace,
    input_format: GpuInputFormat,
    nv_buffer_format: u32,
    visible_w: u32,
    visible_h: u32,
    coded_w: u32,
    coded_h: u32,
    max_bitrate_bps: u32,
    force_idr: bool,
    verify_next_idr_sps: bool,
    retired_broken: bool,
    frame_idx: u32,
    registered: HashMap<usize, RegisteredSurfaceEntry>,
    stream: EncoderStream,
    last_output_pts: Option<u64>,
    d3d_device_raw: usize,
}

unsafe impl Send for NvencHardwareEncoder {}

impl Drop for NvencHardwareEncoder {
    fn drop(&mut self) {
        if !self.encoder.is_null() {
            if let Some(unreg) = self.lib.fns.nv_enc_unregister_resource {
                for (_, entry) in self.registered.drain() {
                    if !entry.reg_handle.is_null() {
                        unsafe {
                            let _ = unreg(self.encoder, entry.reg_handle);
                        }
                    }
                }
            } else {
                self.registered.clear();
            }
            if !self.bitstream_buf.is_null() {
                if let Some(destroy_bs) = self.lib.fns.nv_enc_destroy_bitstream_buffer {
                    unsafe {
                        let _ = destroy_bs(self.encoder, self.bitstream_buf);
                    }
                }
                self.bitstream_buf = ptr::null_mut();
            }
            if let Some(destroy_enc) = self.lib.fns.nv_enc_destroy_encoder {
                unsafe {
                    let _ = destroy_enc(self.encoder);
                }
            }
            self.encoder = ptr::null_mut();
        }
    }
}

impl NvencHardwareEncoder {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        codec: WinCodecKind,
        color_space: WinColorSpace,
        visible_w: u32,
        visible_h: u32,
        fps: u32,
        bitrate_bps: u32,
        peak_bitrate_bps: u32,
        dev: &ID3D11Device,
    ) -> Result<Self, String> {
        if !is_nvidia_d3d11_device(dev) {
            return Err("当前 D3D11 适配器非 NVIDIA GPU".into());
        }
        let (input_format, nv_buffer_format, profile_guid, chroma_idc, bit_depth_m8) = match codec {
            WinCodecKind::Hevc10BitMain10 => (
                GpuInputFormat::P010,
                NV_ENC_BUFFER_FORMAT_YUV420_10BIT,
                NV_ENC_HEVC_PROFILE_MAIN10_GUID,
                1u32,
                2u32,
            ),
            WinCodecKind::Hevc8Bit444 => (
                GpuInputFormat::Ayuv,
                NV_ENC_BUFFER_FORMAT_AYUV,
                NV_ENC_HEVC_PROFILE_FREXT_GUID,
                3u32,
                0u32,
            ),
            WinCodecKind::Hevc10Bit444 => (
                // RD-057: 10-bit 4:4:4 HDR10 走前置 PQ RGB (`ABGR10`) 直入 NVENC，严禁前置转 YCbCr
                GpuInputFormat::Abgr10,
                NV_ENC_BUFFER_FORMAT_ABGR10,
                NV_ENC_HEVC_PROFILE_FREXT_GUID,
                3u32,
                2u32,
            ),
            _ => return Err(format!("NVENC 高规格后端不用于 {codec:?}")),
        };

        let lib = NvencLibrary::load()?;
        let open_fn = lib
            .fns
            .nv_enc_open_encode_session_ex
            .ok_or("NVENC 缺少 nvEncOpenEncodeSessionEx")?;
        let caps_fn = lib
            .fns
            .nv_enc_get_encode_caps
            .ok_or("NVENC 缺少 nvEncGetEncodeCaps")?;
        let preset_fn = lib
            .fns
            .nv_enc_get_encode_preset_config_ex
            .ok_or("NVENC 缺少 nvEncGetEncodePresetConfigEx")?;
        let init_fn = lib
            .fns
            .nv_enc_initialize_encoder
            .ok_or("NVENC 缺少 nvEncInitializeEncoder")?;
        let create_bs_fn = lib
            .fns
            .nv_enc_create_bitstream_buffer
            .ok_or("NVENC 缺少 nvEncCreateBitstreamBuffer")?;
        let destroy_enc_fn = lib
            .fns
            .nv_enc_destroy_encoder
            .ok_or("NVENC 缺少 nvEncDestroyEncoder")?;

        let mut open_params = NvEncOpenEncodeSessionExParams {
            version: NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER,
            device_type: NV_ENC_DEVICE_TYPE_DIRECTX,
            device: dev.as_raw(),
            api_version: NVENCAPI_VERSION,
            ..Default::default()
        };
        let mut encoder: *mut c_void = ptr::null_mut();
        let st_open = unsafe { open_fn(&mut open_params, &mut encoder) };
        if st_open != NV_ENC_SUCCESS || encoder.is_null() {
            return Err(format!("nvEncOpenEncodeSessionEx 失败 ({st_open})"));
        }

        let query_cap = |cap: u32| -> i32 {
            let mut p = NvEncCapsParam {
                version: NV_ENC_CAPS_PARAM_VER,
                caps_to_query: cap,
                ..Default::default()
            };
            let mut val = 0i32;
            let st = unsafe { caps_fn(encoder, NV_ENC_CODEC_HEVC_GUID, &mut p, &mut val) };
            if st == NV_ENC_SUCCESS {
                val
            } else {
                0
            }
        };

        if chroma_idc == 3 && query_cap(NV_ENC_CAPS_SUPPORT_YUV444_ENCODE) == 0 {
            unsafe {
                let _ = destroy_enc_fn(encoder);
            }
            return Err("NVIDIA GPU 不支持 HEVC 4:4:4 硬件编码".into());
        }
        if bit_depth_m8 > 0 && query_cap(NV_ENC_CAPS_SUPPORT_10BIT_ENCODE) == 0 {
            unsafe {
                let _ = destroy_enc_fn(encoder);
            }
            return Err("NVIDIA GPU 不支持 HEVC 10-bit 硬件编码".into());
        }

        let coded_w = align16(visible_w);
        let coded_h = align16(visible_h);
        let fps = fps.clamp(15, 240);
        let bitrate_bps = bitrate_bps.clamp(500_000, MAX_BITRATE_BPS);
        let auto_peak = if fps > 60 { 180_000_000 } else { 75_000_000 };
        let req_peak = if peak_bitrate_bps > 0 {
            peak_bitrate_bps
        } else {
            auto_peak
        };
        let max_bitrate_bps = ((u64::from(bitrate_bps) * 15) / 10)
            .max(u64::from(req_peak))
            .min(u64::from(MAX_BITRATE_BPS)) as u32;
        let vbv_bits = (max_bitrate_bps / 5).clamp(4 * 1024 * 1024, 64 * 1024 * 1024);

        let mut preset_cfg = NvEncPresetConfig {
            version: NV_ENC_PRESET_CONFIG_VER,
            preset_cfg: NvEncConfig {
                version: NV_ENC_CONFIG_VER,
                ..Default::default()
            },
            ..Default::default()
        };
        let st_preset = unsafe {
            preset_fn(
                encoder,
                NV_ENC_CODEC_HEVC_GUID,
                NV_ENC_PRESET_P1_GUID,
                NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY,
                &mut preset_cfg,
            )
        };
        if st_preset != NV_ENC_SUCCESS {
            unsafe {
                let _ = destroy_enc_fn(encoder);
            }
            return Err(format!("nvEncGetEncodePresetConfigEx(P1/ULL) 失败 ({st_preset})"));
        }

        let mut enc_config = Box::new(preset_cfg.preset_cfg);
        enc_config.version = NV_ENC_CONFIG_VER;
        enc_config.profile_guid = profile_guid;
        enc_config.gop_length = fps.saturating_mul(5);
        enc_config.frame_interval_p = 1; // 0 B-frames
        enc_config.rc_params.rate_control_mode = NV_ENC_PARAMS_RC_VBR;
        enc_config.rc_params.average_bit_rate = bitrate_bps;
        enc_config.rc_params.max_bit_rate = max_bitrate_bps;
        enc_config.rc_params.vbv_buffer_size = vbv_bits;
        enc_config.rc_params.vbv_initial_delay = vbv_bits / 2;
        enc_config.rc_params.lookahead_depth = 0;

        let high_tier = (u64::from(coded_w) * u64::from(coded_h) > 2560 * 1440 && fps > 120)
            || max_bitrate_bps > 120_000_000;
        let level = if high_tier {
            if max_bitrate_bps > 240_000_000 {
                NV_ENC_LEVEL_HEVC_62
            } else {
                NV_ENC_LEVEL_HEVC_61
            }
        } else if u64::from(coded_w) * u64::from(coded_h) >= 3840 * 2160 {
            NV_ENC_LEVEL_HEVC_51
        } else {
            NV_ENC_LEVEL_AUTOSELECT
        };

        unsafe {
            let hevc = &mut enc_config.encode_codec_config.hevc_config;
            hevc.level = level;
            hevc.tier = if high_tier || u64::from(coded_w) * u64::from(coded_h) >= 3840 * 2160 {
                NV_ENC_TIER_HEVC_HIGH
            } else {
                0
            };
            hevc.idr_period = enc_config.gop_length;
            hevc.max_num_ref_frames_in_dpb = 1;
            hevc.set_repeat_sps_pps(true);
            hevc.set_chroma_format_idc(chroma_idc);
            hevc.set_pixel_bit_depth_minus8(bit_depth_m8);
            hevc.hevc_vui_parameters = match color_space {
                WinColorSpace::Hdr10PqBt2020 => NvEncConfigHevcVuiParameters {
                    video_signal_type_present_flag: 1,
                    video_format: 5,
                    video_full_range_flag: 0,
                    colour_description_present_flag: 1,
                    colour_primaries: 9,
                    transfer_characteristics: 16,
                    colour_matrix: 9,
                    ..Default::default()
                },
                WinColorSpace::SdrBt709 => NvEncConfigHevcVuiParameters {
                    video_signal_type_present_flag: 1,
                    video_format: 5,
                    video_full_range_flag: 0,
                    colour_description_present_flag: 1,
                    colour_primaries: 1,
                    transfer_characteristics: 1,
                    colour_matrix: 1,
                    ..Default::default()
                },
            };
        }

        let mut init_params = Box::new(NvEncInitializeParams {
            version: NV_ENC_INITIALIZE_PARAMS_VER,
            encode_guid: NV_ENC_CODEC_HEVC_GUID,
            preset_guid: NV_ENC_PRESET_P1_GUID,
            encode_width: coded_w,
            encode_height: coded_h,
            dar_width: visible_w,
            dar_height: visible_h,
            frame_rate_num: fps,
            frame_rate_den: 1,
            enable_encode_async: 0,
            enable_ptd: 1,
            encode_config: &mut *enc_config,
            max_encode_width: coded_w,
            max_encode_height: coded_h,
            tuning_info: NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY,
            buffer_format: nv_buffer_format,
            ..Default::default()
        });

        let mut st_init = unsafe { init_fn(encoder, &mut *init_params) };
        if st_init != NV_ENC_SUCCESS && level != NV_ENC_LEVEL_AUTOSELECT {
            enc_config.encode_codec_config.hevc_config.level = NV_ENC_LEVEL_AUTOSELECT;
            st_init = unsafe { init_fn(encoder, &mut *init_params) };
        }
        if st_init != NV_ENC_SUCCESS {
            unsafe {
                let _ = destroy_enc_fn(encoder);
            }
            return Err(format!(
                "nvEncInitializeEncoder({codec:?}, {coded_w}x{coded_h}@{fps}) 失败 ({st_init})"
            ));
        }

        let mut bs_req = NvEncCreateBitstreamBuffer {
            version: NV_ENC_CREATE_BITSTREAM_BUFFER_VER,
            ..Default::default()
        };
        let st_bs = unsafe { create_bs_fn(encoder, &mut bs_req) };
        if st_bs != NV_ENC_SUCCESS || bs_req.bitstream_buffer.is_null() {
            unsafe {
                let _ = destroy_enc_fn(encoder);
            }
            return Err(format!("nvEncCreateBitstreamBuffer 失败 ({st_bs})"));
        }

        Ok(Self {
            lib,
            encoder,
            bitstream_buf: bs_req.bitstream_buffer,
            init_params,
            enc_config,
            codec,
            color_space,
            input_format,
            nv_buffer_format,
            visible_w,
            visible_h,
            coded_w,
            coded_h,
            max_bitrate_bps,
            force_idr: true,
            verify_next_idr_sps: true,
            retired_broken: false,
            frame_idx: 0,
            registered: HashMap::with_capacity(MAX_REGISTERED_SURFACES),
            stream: EncoderStream::default(),
            last_output_pts: None,
            d3d_device_raw: dev.as_raw() as usize,
        })
    }

    fn prune_dead_registrations(&mut self) {
        let Some(unreg) = self.lib.fns.nv_enc_unregister_resource else {
            return;
        };
        let dead_keys: Vec<usize> = self
            .registered
            .iter()
            .filter_map(|(&k, e)| e.weak_surface.strong_count().eq(&0).then_some(k))
            .collect();
        for k in dead_keys {
            if let Some(entry) = self.registered.remove(&k) {
                if !entry.reg_handle.is_null() {
                    unsafe {
                        let _ = unreg(self.encoder, entry.reg_handle);
                    }
                }
            }
        }
    }

    fn ensure_registered(&mut self, surface: &Arc<Surface>) -> Result<*mut c_void, String> {
        let raw_key = surface.texture.as_raw() as usize;
        if let Some(existing) = self.registered.get(&raw_key) {
            if existing.weak_surface.upgrade().is_some() {
                return Ok(existing.reg_handle);
            }
        }
        self.prune_dead_registrations();
        if self.registered.len() >= MAX_REGISTERED_SURFACES {
            if let Some(unreg) = self.lib.fns.nv_enc_unregister_resource {
                if let Some((&evict_k, _)) = self.registered.iter().next() {
                    if let Some(evicted) = self.registered.remove(&evict_k) {
                        unsafe {
                            let _ = unreg(self.encoder, evicted.reg_handle);
                        }
                    }
                }
            }
        }

        let reg_fn = self
            .lib
            .fns
            .nv_enc_register_resource
            .ok_or("NVENC 缺少 nvEncRegisterResource")?;
        let mut reg = NvEncRegisterResource {
            version: NV_ENC_REGISTER_RESOURCE_VER,
            resource_type: NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX,
            width: self.coded_w,
            height: self.coded_h,
            pitch: 0,
            sub_resource_index: 0,
            resource_to_register: surface.texture.as_raw(),
            buffer_format: self.nv_buffer_format,
            buffer_usage: NV_ENC_BUFFER_USAGE_INPUT_IMAGE,
            ..Default::default()
        };
        let st = unsafe { reg_fn(self.encoder, &mut reg) };
        if st != NV_ENC_SUCCESS || reg.registered_resource.is_null() {
            return Err(format!("nvEncRegisterResource 失败 ({st})"));
        }
        self.registered.insert(
            raw_key,
            RegisteredSurfaceEntry {
                reg_handle: reg.registered_resource,
                weak_surface: Arc::downgrade(surface),
            },
        );
        Ok(reg.registered_resource)
    }
}

impl VideoEncoderBackend for NvencHardwareEncoder {
    fn input_format(&self) -> GpuInputFormat {
        self.input_format
    }

    fn config_status(&self) -> EncoderConfigStatus {
        EncoderConfigStatus {
            rate_control_configured: true,
            gop_configured: true,
            max_bitrate_configured: true,
        }
    }

    fn is_hardware(&self) -> bool {
        true
    }

    fn supports_d3d11_zero_copy(&self) -> bool {
        true
    }

    fn arm(&mut self, _wake: Arc<EncoderWake>) {}

    fn can_submit(&self) -> bool {
        !self.retired_broken
    }

    fn in_flight(&self) -> usize {
        0
    }

    fn has_reapable(&self) -> bool {
        false
    }

    fn needs_poll(&self) -> bool {
        false
    }

    fn deadline(&self) -> Option<Instant> {
        None
    }

    fn request_keyframe(&mut self) {
        self.force_idr = true;
    }

    fn set_bitrate(&mut self, bitrate_bps: u32) -> bool {
        if self.retired_broken {
            return false;
        }
        let Some(reconf_fn) = self.lib.fns.nv_enc_reconfigure_encoder else {
            return false;
        };
        let clamped = bitrate_bps.clamp(500_000, MAX_BITRATE_BPS);
        let max_bps = self
            .max_bitrate_bps
            .max(((u64::from(clamped) * 15) / 10).min(u64::from(MAX_BITRATE_BPS)) as u32);
        let vbv_bits = (max_bps / 5).clamp(4 * 1024 * 1024, 64 * 1024 * 1024);

        let mut next_cfg = *self.enc_config;
        next_cfg.rc_params.average_bit_rate = clamped;
        next_cfg.rc_params.max_bit_rate = max_bps;
        next_cfg.rc_params.vbv_buffer_size = vbv_bits;
        next_cfg.rc_params.vbv_initial_delay = vbv_bits / 2;

        let mut next_init = *self.init_params;
        next_init.encode_config = &mut next_cfg;

        let mut reconf = NvEncReconfigureParams {
            version: NV_ENC_RECONFIGURE_PARAMS_VER,
            re_init_encode_params: next_init,
            bitfields: 0,
            reserved: 0,
        };
        let st = unsafe { reconf_fn(self.encoder, &mut reconf) };
        if st != NV_ENC_SUCCESS {
            return false;
        }
        *self.enc_config = next_cfg;
        self.init_params.encode_config = &mut *self.enc_config;
        self.max_bitrate_bps = max_bps;
        true
    }

    fn encode_surface(
        &mut self,
        surface: Arc<Surface>,
        pts_us: u64,
    ) -> Result<Vec<EncodedPacket>, String> {
        if self.retired_broken {
            return Err("NVENC 编码器已隔离退役".into());
        }
        if surface.device().as_raw() as usize != self.d3d_device_raw {
            return Err("NVENC 编码器与采集 D3D11 设备不一致".into());
        }

        let reg_handle = self.ensure_registered(&surface)?;
        let map_fn = self
            .lib
            .fns
            .nv_enc_map_input_resource
            .ok_or("NVENC 缺少 nvEncMapInputResource")?;
        let unmap_fn = self
            .lib
            .fns
            .nv_enc_unmap_input_resource
            .ok_or("NVENC 缺少 nvEncUnmapInputResource")?;
        let enc_fn = self
            .lib
            .fns
            .nv_enc_encode_picture
            .ok_or("NVENC 缺少 nvEncEncodePicture")?;
        let lock_bs_fn = self
            .lib
            .fns
            .nv_enc_lock_bitstream
            .ok_or("NVENC 缺少 nvEncLockBitstream")?;
        let unlock_bs_fn = self
            .lib
            .fns
            .nv_enc_unlock_bitstream
            .ok_or("NVENC 缺少 nvEncUnlockBitstream")?;

        let mut map = NvEncMapInputResource {
            version: NV_ENC_MAP_INPUT_RESOURCE_VER,
            registered_resource: reg_handle,
            ..Default::default()
        };
        let st_map = unsafe { map_fn(self.encoder, &mut map) };
        if st_map != NV_ENC_SUCCESS || map.mapped_resource.is_null() {
            return Err(format!("nvEncMapInputResource 失败 ({st_map})"));
        }

        let mut pic = NvEncPicParams {
            version: NV_ENC_PIC_PARAMS_VER,
            input_width: self.coded_w,
            input_height: self.coded_h,
            input_pitch: 0,
            encode_pic_flags: if self.force_idr {
                NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS
            } else {
                0
            },
            frame_idx: self.frame_idx,
            input_time_stamp: pts_us,
            input_duration: 0,
            input_buffer: map.mapped_resource,
            output_bitstream: self.bitstream_buf,
            buffer_fmt: map.mapped_buffer_fmt,
            picture_struct: NV_ENC_PIC_STRUCT_FRAME,
            picture_type: NV_ENC_PIC_TYPE_UNKNOWN,
            ..Default::default()
        };
        self.frame_idx = self.frame_idx.wrapping_add(1);

        let st_enc = unsafe { enc_fn(self.encoder, &mut pic) };
        unsafe {
            let _ = unmap_fn(self.encoder, map.mapped_resource);
        }
        if st_enc == NV_ENC_ERR_NEED_MORE_INPUT {
            self.force_idr = false;
            return Ok(Vec::new());
        }
        if st_enc != NV_ENC_SUCCESS {
            return Err(format!("nvEncEncodePicture 失败 ({st_enc})"));
        }
        self.force_idr = false;

        let mut lock = NvEncLockBitstream {
            version: NV_ENC_LOCK_BITSTREAM_VER,
            output_bitstream: self.bitstream_buf,
            ..Default::default()
        };
        let st_lock = unsafe { lock_bs_fn(self.encoder, &mut lock) };
        if st_lock != NV_ENC_SUCCESS {
            return Err(format!("nvEncLockBitstream 失败 ({st_lock})"));
        }
        let raw = if !lock.bitstream_buffer_ptr.is_null() && lock.bitstream_size_in_bytes > 0 {
            unsafe {
                std::slice::from_raw_parts(
                    lock.bitstream_buffer_ptr as *const u8,
                    lock.bitstream_size_in_bytes as usize,
                )
                .to_vec()
            }
        } else {
            Vec::new()
        };
        unsafe {
            let _ = unlock_bs_fn(self.encoder, self.bitstream_buf);
        }
        if raw.is_empty() {
            return Ok(Vec::new());
        }
        let Some((is_idr, bytes)) = self.stream.packet(self.codec, raw)? else {
            return Ok(Vec::new());
        };
        if is_idr && self.verify_next_idr_sps {
            let sps = parse_hevc_sps_from_annex_b(&bytes)
                .ok_or("NVENC 首帧 IDR 缺少可解析 HEVC SPS")?;
            if !sps.matches_target(self.codec, self.color_space) {
                self.retired_broken = true;
                return Err(format!(
                    "NVENC SPS/VUI 与协商配置不符: 期望 ({:?}, {:?}), 实测 {:?}",
                    self.codec, self.color_space, sps
                ));
            }
            self.verify_next_idr_sps = false;
        }
        let pts = if self.last_output_pts.is_some_and(|last| pts_us <= last) {
            self.last_output_pts.unwrap().saturating_add(1)
        } else {
            pts_us
        };
        self.last_output_pts = Some(pts);
        Ok(vec![EncodedPacket {
            capture_gen: 0,
            is_idr,
            pts_us: pts,
            codec: self.codec,
            coded_width: self.coded_w as u16,
            coded_height: self.coded_h as u16,
            visible_width: self.visible_w as u16,
            visible_height: self.visible_h as u16,
            annex_b: Bytes::from(bytes),
        }])
    }

    fn encode_cpu(
        &mut self,
        _frame: CpuFrameView<'_>,
        _pts_us: u64,
    ) -> Result<Vec<EncodedPacket>, String> {
        Err("NVENC 高规格编码后端仅支持 D3D11 零拷贝表面输入".into())
    }

    fn poll(&mut self) -> Result<Vec<EncodedPacket>, String> {
        Ok(Vec::new())
    }
}

/// 分层与分档真机探测（§6.3 & RD-036 & RD-057）：
/// 1. 仅在 NVIDIA D3D11 适配器上执行；先核验对应离线色彩转换着色器回读（含 RD-057 `ScrgbToAbgr10PqRgb`）；
/// 2. 640×480 快速筛选后，以目标 3840×2160 按 144 fps -> 60 fps 依次试建并产出经 HEVC SPS/VUI 核实的真实 IDR。
pub fn probe_nvenc_encoder(codec: WinCodecKind, color: WinColorSpace) -> Option<u32> {
    let Ok((dev, ctx)) = crate::capture::create_d3d11_device() else {
        return None;
    };
    if !is_nvidia_d3d11_device(&dev) {
        return None;
    }
    let convert_mode = match (codec, color) {
        (WinCodecKind::Hevc10BitMain10, WinColorSpace::Hdr10PqBt2020) => {
            crate::hdr_shader::HdrConvertMode::ScrgbToP010
        }
        (WinCodecKind::Hevc8Bit444, WinColorSpace::SdrBt709) => {
            crate::hdr_shader::HdrConvertMode::BgraToAyuv
        }
        (WinCodecKind::Hevc10Bit444, WinColorSpace::Hdr10PqBt2020) => {
            crate::hdr_shader::HdrConvertMode::ScrgbToAbgr10PqRgb { swap_rb: false }
        }
        _ => return None,
    };
    let Ok(_) = crate::hdr_shader::verify_gpu_conversion_readback(&dev, &ctx, convert_mode) else {
        return None;
    };
    let Ok((_, bind_flags)) =
        crate::hdr_shader::HdrShaderPipeline::choose_path_and_bind_flags(&dev, convert_mode)
    else {
        return None;
    };

    if NvencHardwareEncoder::new(codec, color, 640, 480, 60, 4_000_000, 12_000_000, &dev).is_err() {
        return None;
    }

    let max_fps_cap = crate::capture::capture_fps_limit();
    let tiers: &[u32] = if max_fps_cap >= 144 { &[144, 60] } else { &[60] };
    tiers
        .iter()
        .find(|&&fps| {
            probe_nvenc_4k_tier(
                &dev,
                &ctx,
                codec,
                color,
                convert_mode.dst_format(),
                bind_flags,
                fps,
            )
            .is_ok()
        })
        .copied()
}

fn probe_nvenc_4k_tier(
    dev: &ID3D11Device,
    ctx: &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    codec: WinCodecKind,
    color: WinColorSpace,
    dxgi_fmt: DXGI_FORMAT,
    bind_flags: u32,
    fps: u32,
) -> Result<(), String> {
    let peak = if fps > 60 { 180_000_000 } else { 75_000_000 };
    let mut enc = NvencHardwareEncoder::new(codec, color, 3840, 2160, fps, 25_000_000, peak, dev)?;
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 3840,
        Height: 2160,
        MipLevels: 1,
        ArraySize: 1,
        Format: dxgi_fmt,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind_flags,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let surf = Surface::allocate(dev, &desc)?;
    surf.mark_gpu_work(ctx);
    unsafe { ctx.Flush() };

    let deadline = Instant::now() + Duration::from_millis(1500);
    for i in 0..2u64 {
        if Instant::now() >= deadline {
            break;
        }
        for pkt in enc.encode_surface(surf.clone(), (i + 1) * 16_666)? {
            if pkt.is_idr {
                return Ok(());
            }
        }
    }
    Err(format!("NVENC {codec:?} 4K@{fps} 未产出合格 IDR"))
}

// Compile-time ABI sanity checks
const _: () = {
    assert!(NV_ENC_BUFFER_FORMAT_YUV420_10BIT == 0x0001_0000);
    assert!(NV_ENC_BUFFER_FORMAT_ARGB == 0x0100_0000);
    assert!(NV_ENC_BUFFER_FORMAT_AYUV == 0x0400_0000);
    assert!(NV_ENC_BUFFER_FORMAT_ABGR10 == 0x2000_0000);
    assert!(size_of::<NvEncConfigHevcVuiParameters>() == 28 * 4);
    assert!(size_of::<NvEncodeApiFunctionList>() == 8 + 318 * 8);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvenc_struct_versions_and_hevc_bitfields_match_sdk_12_0() {
        assert_eq!(NVENCAPI_VERSION, 12);
        assert_eq!(NV_ENCODE_API_FUNCTION_LIST_VER, 0x7002_000c);
        assert_eq!(NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER, 0x7001_000c);
        assert_eq!(NV_ENC_CONFIG_VER, 0xf008_000c);
        assert_eq!(NV_ENC_PRESET_CONFIG_VER, 0xf004_000c);
        assert_eq!(NV_ENC_INITIALIZE_PARAMS_VER, 0xf005_000c);
        assert_eq!(NV_ENC_REGISTER_RESOURCE_VER, 0x7003_000c);
        assert_eq!(NV_ENC_PIC_PARAMS_VER, 0xf004_000c);
        assert_eq!(NV_ENC_LOCK_BITSTREAM_VER, 0x7001_000c);

        let mut hevc = NvEncConfigHevc120::default();
        hevc.set_repeat_sps_pps(true);
        hevc.set_chroma_format_idc(3);
        hevc.set_pixel_bit_depth_minus8(2);
        assert_eq!((hevc.bitfields >> 7) & 1, 1);
        assert_eq!((hevc.bitfields >> 6) & 1, 0);
        assert_eq!((hevc.bitfields >> 9) & 0x3, 3);
        assert_eq!((hevc.bitfields >> 11) & 0x7, 2);
    }

    #[test]
    fn nvenc_guids_match_sdk_header() {
        assert_eq!(NV_ENC_CODEC_HEVC_GUID.data1, 0x790c_dc88);
        assert_eq!(NV_ENC_HEVC_PROFILE_MAIN10_GUID.data1, 0xfa4d_2b6c);
        assert_eq!(NV_ENC_HEVC_PROFILE_FREXT_GUID.data1, 0x51ec_32b5);
        assert_eq!(NV_ENC_PRESET_P1_GUID.data1, 0xfc0a_8d3e);
    }
}
