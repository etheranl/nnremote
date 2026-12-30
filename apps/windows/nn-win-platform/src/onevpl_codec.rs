//! Intel oneVPL（`libmfx64-gen.dll`）D3D11 零拷贝硬件 HEVC 编码后端（§6.2 & RD-036）：
//! - 零外带 DLL：按采集 `ID3D11Device` 的 `AdapterLuid` 匹配对应 Intel 显示适配器 PnP 软件键
//!   `DriverStorePathForVPL`，规范化后强制校验路径前缀位于 `%SystemRoot%\System32\DriverStore\FileRepository\`，
//!   以 `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32` 直载 `libmfx64-gen.dll`；
//! - 严禁混用 Dispatcher 与 Runtime API：仅绑定 Runtime 实现层导出（`MFXQueryImplsDescription` /
//!   `MFXReleaseImplDescription` / `MFXInitialize` 及 `MFXVideoCORE_*` / `MFXVideoENCODE_*` / `MFXClose`）；
//! - 统一配置 `BRCParamMultiplier = 16`（突破 `mfxU16` 65.5 Mbps 限制至 >1 Gbps）、`MFX_TIER_HEVC_HIGH`、
//!   `mfxExtVideoSignalInfo`（原生硬件 BT.2020 ST.2084 PQ / BT.709 VUI）；
//! - 承接 `Hevc10BitMain10`（`P010`）、`Hevc8Bit444`（`AYUV`）与 `Hevc10Bit444`（`Y410`）；
//! - 输入表面锁定（`Data.Locked == 0`）与输出同步（`SyncOperation`）解耦记账，仅在三项全部就绪后归还 `Arc<Surface>`。

use crate::capture_surface::Surface;
use crate::encoder_backend::{CpuFrameView, EncoderConfigStatus, GpuInputFormat, VideoEncoderBackend};
use crate::encoder_stream::{parse_hevc_sps_from_annex_b, EncoderStream};
use crate::pacing::{MAX_INFLIGHT, WATCHDOG};
use crate::types::{EncodedPacket, WinCodecKind, WinColorSpace};
use crate::video_wake::EncoderWake;

use bytes::Bytes;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiCreateDeviceInfoList, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
    SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW, SetupDiGetDeviceRegistryPropertyW,
    SetupDiOpenDevRegKey, SetupDiOpenDeviceInterfaceW, DICS_FLAG_GLOBAL, DIGCF_PRESENT, DIREG_DRV,
    SPDRP_HARDWAREID, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, DISPLAYCONFIG_ADAPTER_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER,
};
use windows::Win32::Foundation::{FreeLibrary, HMODULE, LUID};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11Texture2D, D3D11_BIND_DECODER, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_AYUV, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_FORMAT_Y410,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, DXGI_ADAPTER_DESC};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegQueryValueExW, HKEY, KEY_READ, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
};
use windows_core::{Interface, GUID, PCSTR, PCWSTR};

const INTEL_VENDOR_ID: u32 = 0x8086;
const GUID_DEVCLASS_DISPLAY: GUID = GUID::from_u128(0x4d36e968_e325_11ce_bfc1_08002be10318);
const MAX_BITRATE_BPS: u32 = 500_000_000;
const BRC_MULTIPLIER: u16 = 16;
const MIN_BITSTREAM_CAP_BYTES: usize = 2 * 1024 * 1024;

// ---- Intel oneVPL 2.x Runtime C ABI constants ----
const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

const MFX_CODEC_HEVC: u32 = fourcc(b'H', b'E', b'V', b'C');
const MFX_FOURCC_NV12: u32 = fourcc(b'N', b'V', b'1', b'2');
const MFX_FOURCC_P010: u32 = fourcc(b'P', b'0', b'1', b'0');
const MFX_FOURCC_AYUV: u32 = fourcc(b'A', b'Y', b'U', b'V');
const MFX_FOURCC_Y410: u32 = fourcc(b'Y', b'4', b'1', b'0');
const MFX_EXTBUFF_VIDEO_SIGNAL_INFO: u32 = fourcc(b'V', b'S', b'I', b'N');

const MFX_ACCEL_MODE_VIA_D3D11: i32 = 0x0300;
const MFX_IMPL_TYPE_HARDWARE: i32 = 2;
const MFX_IMPLCAPS_IMPLDESCSTRUCTURE: i32 = 1;
const MFX_HANDLE_D3D11_DEVICE: i32 = 3;

const MFX_CHROMAFORMAT_YUV420: u16 = 1;
const MFX_CHROMAFORMAT_YUV444: u16 = 3;
const MFX_PICSTRUCT_PROGRESSIVE: u16 = 1;

const MFX_PROFILE_HEVC_MAIN10: u16 = 2;
const MFX_PROFILE_HEVC_REXT: u16 = 4;
const MFX_TIER_HEVC_HIGH: u16 = 0x100;
const MFX_LEVEL_HEVC_51: u16 = 51;
const MFX_LEVEL_HEVC_61: u16 = 61;
const MFX_LEVEL_HEVC_62: u16 = 62;

const MFX_CODINGOPTION_ON: u16 = 0x0010;
const MFX_TARGETUSAGE_BEST_SPEED: u16 = 7;
const MFX_RATECONTROL_VBR: u16 = 2;
const MFX_GOP_CLOSED: u16 = 1;
const MFX_GOP_STRICT: u16 = 2;
const MFX_IOPATTERN_IN_VIDEO_MEMORY: u16 = 0x01;

const MFX_FRAMETYPE_I: u16 = 0x0001;
const MFX_FRAMETYPE_REF: u16 = 0x0040;
const MFX_FRAMETYPE_IDR: u16 = 0x0080;

const MFX_MEMTYPE_EXTERNAL_FRAME: u16 = 0x0001;
const MFX_MEMTYPE_VIDEO_MEMORY_DECODER_TARGET: u16 = 0x0010;
const MFX_MEMTYPE_FROM_ENCODE: u16 = 0x2000;

const MFX_ERR_NONE: i32 = 0;
const MFX_ERR_UNKNOWN: i32 = -1;
const MFX_ERR_UNSUPPORTED: i32 = -3;
const MFX_ERR_MORE_DATA: i32 = -10;
const MFX_ERR_MORE_BITSTREAM: i32 = -13;
const MFX_WRN_IN_EXECUTION: i32 = 1;
const MFX_WRN_DEVICE_BUSY: i32 = 2;

type MfxStatus = i32;
type MfxSession = *mut c_void;
type MfxSyncPoint = *mut c_void;
type MfxHdl = *mut c_void;
type MfxMemId = *mut c_void;

// ---- Intel oneVPL 2.x Runtime C ABI structs (x86_64 Windows) ----
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct MfxVersion {
    minor: u16,
    major: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MfxExtBuffer {
    buffer_id: u32,
    buffer_sz: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxInitializationParam {
    acceleration_mode: i32,
    device_copy: u16,
    reserved: [u16; 2],
    num_ext_param: u16,
    reserved2: u16,
    ext_param: *mut *mut MfxExtBuffer,
    // Zero-filled tail guarantees ABI safety across minor 2.x expansions passed by hidden ptr on Win64.
    reserved_tail: [u64; 12],
}

impl Default for MfxInitializationParam {
    fn default() -> Self {
        Self {
            acceleration_mode: MFX_ACCEL_MODE_VIA_D3D11,
            device_copy: 0,
            reserved: [0; 2],
            num_ext_param: 0,
            reserved2: 0,
            ext_param: ptr::null_mut(),
            reserved_tail: [0; 12],
        }
    }
}

/// Prefix of `mfxImplDescription` (verifies API 2.x + Intel VendorID without assuming tail layout).
#[repr(C)]
struct MfxImplDescriptionHeader {
    struct_version: u16,
    _pad0: u16,
    impl_type: i32,
    acceleration_mode: i32,
    api_version: MfxVersion,
    impl_name: [u8; 32],
    license: [u8; 128],
    keywords: [u8; 128],
    vendor_id: u32,
    vendor_impl_id: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MfxFrameInfo {
    reserved: [u32; 4],
    reserved4: u16,
    bit_depth_luma: u16,
    bit_depth_chroma: u16,
    shift: u16,
    frame_id: [u16; 4],
    fourcc: u32,
    width: u16,
    height: u16,
    crop_x: u16,
    crop_y: u16,
    crop_w: u16,
    crop_h: u16,
    frame_rate_ext_n: u32,
    frame_rate_ext_d: u32,
    reserved3: u16,
    aspect_ratio_w: u16,
    aspect_ratio_h: u16,
    pic_struct: u16,
    chroma_format: u16,
    reserved2: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxInfoMfx {
    reserved: [u32; 7],
    low_power: u16,
    brc_param_multiplier: u16,
    frame_info: MfxFrameInfo,
    codec_id: u32,
    codec_profile: u16,
    codec_level: u16,
    num_thread: u16,
    // Encode union arm:
    target_usage: u16,
    gop_pic_size: u16,
    gop_ref_dist: u16,
    gop_opt_flag: u16,
    idr_interval: u16,
    rate_control_method: u16,
    initial_delay_in_kb: u16,
    buffer_size_in_kb: u16,
    target_kbps: u16,
    max_kbps: u16,
    num_slice: u16,
    num_ref_frame: u16,
    encoded_order: u16,
    // Pad to match sizeof(mfxInfoVPP) == 168 bytes inside mfxVideoParam's union!
    _union_pad: [u8; 32],
}

impl Default for MfxInfoMfx {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxVideoParam {
    alloc_id: u32,
    reserved: [u32; 2],
    reserved3: u16,
    async_depth: u16,
    mfx: MfxInfoMfx,
    protected: u16,
    io_pattern: u16,
    ext_param: *mut *mut MfxExtBuffer,
    num_ext_param: u16,
    reserved2: u16,
}

impl Default for MfxVideoParam {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MfxExtVideoSignalInfo {
    header: MfxExtBuffer,
    video_format: u16,
    video_full_range: u16,
    colour_description_present: u16,
    colour_primaries: u16,
    transfer_characteristics: u16,
    matrix_coefficients: u16,
    reserved: [u16; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxFrameData {
    ext_param: *mut *mut MfxExtBuffer,
    num_ext_param: u16,
    reserved: [u16; 9],
    mem_type: u16,
    pitch_high: u16,
    time_stamp: u64,
    frame_order: u32,
    locked: u16,
    pitch_low: u16,
    y: *mut u8,
    uv: *mut u8,
    v: *mut u8,
    a: *mut u8,
    mem_id: MfxMemId,
    corrupted: u16,
    data_flag: u16,
}

impl Default for MfxFrameData {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxFrameSurface1 {
    frame_interface: *mut c_void,
    reserved: [u32; 2],
    info: MfxFrameInfo,
    data: MfxFrameData,
}

impl Default for MfxFrameSurface1 {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxBitstream {
    encrypted_data: *mut c_void,
    ext_param: *mut *mut MfxExtBuffer,
    num_ext_param: u16,
    codec_id: u32,
    decode_time_stamp: i64,
    time_stamp: u64,
    data: *mut u8,
    data_offset: u32,
    data_length: u32,
    max_length: u32,
    pic_struct: u16,
    frame_type: u16,
    data_flag: u16,
    reserved2: u16,
}

impl Default for MfxBitstream {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxEncodeCtrl {
    header: MfxExtBuffer,
    reserved: [u32; 4],
    reserved1: u16,
    mfx_nal_unit_type: u16,
    skip_frame: u16,
    qp: u16,
    frame_type: u16,
    num_ext_param: u16,
    num_payload: u16,
    reserved2: u16,
    ext_param: *mut *mut MfxExtBuffer,
    payload: *mut *mut c_void,
}

impl Default for MfxEncodeCtrl {
    fn default() -> Self {
        unsafe { zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MfxHdlPair {
    first: MfxHdl,
    second: MfxHdl,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxFrameAllocRequest {
    alloc_id: u32,
    reserved: [u32; 3],
    info: MfxFrameInfo,
    mem_type: u16,
    num_frame_min: u16,
    num_frame_suggested: u16,
    reserved2: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MfxFrameAllocResponse {
    alloc_id: u32,
    reserved: [u32; 2],
    mids: *mut MfxMemId,
    num_frame_actual: u16,
    reserved2: u16,
}

#[repr(C)]
struct MfxFrameAllocator {
    reserved: [u32; 4],
    pthis: MfxHdl,
    alloc: unsafe extern "C" fn(
        MfxHdl,
        *mut MfxFrameAllocRequest,
        *mut MfxFrameAllocResponse,
    ) -> MfxStatus,
    lock: unsafe extern "C" fn(MfxHdl, MfxMemId, *mut MfxFrameData) -> MfxStatus,
    unlock: unsafe extern "C" fn(MfxHdl, MfxMemId, *mut MfxFrameData) -> MfxStatus,
    get_hdl: unsafe extern "C" fn(MfxHdl, MfxMemId, *mut MfxHdl) -> MfxStatus,
    free: unsafe extern "C" fn(MfxHdl, *mut MfxFrameAllocResponse) -> MfxStatus,
}

// Compile-time ABI size guards matching Intel oneVPL 2.x x86_64 Windows headers
const _: () = {
    assert!(size_of::<MfxFrameInfo>() == 68);
    assert!(size_of::<MfxInfoMfx>() == 168);
    assert!(size_of::<MfxVideoParam>() == 208);
    assert!(size_of::<MfxFrameData>() == 96);
    assert!(size_of::<MfxFrameSurface1>() == 184);
    assert!(size_of::<MfxBitstream>() == 72);
    assert!(size_of::<MfxExtVideoSignalInfo>() == 28);
};

// ---- Runtime-only function pointers (never bind Dispatcher MFXLoad/MFXCreateSession) ----
type FnQueryImplsDescription = unsafe extern "C" fn(i32, *mut u32) -> *mut *mut c_void;
type FnReleaseImplDescription = unsafe extern "C" fn(*mut c_void) -> MfxStatus;
type FnInitialize = unsafe extern "C" fn(MfxInitializationParam, *mut MfxSession) -> MfxStatus;
type FnQueryVersion = unsafe extern "C" fn(MfxSession, *mut MfxVersion) -> MfxStatus;
type FnSetHandle = unsafe extern "C" fn(MfxSession, i32, MfxHdl) -> MfxStatus;
type FnSetFrameAllocator = unsafe extern "C" fn(MfxSession, *mut MfxFrameAllocator) -> MfxStatus;
type FnEncodeQuery =
    unsafe extern "C" fn(MfxSession, *mut MfxVideoParam, *mut MfxVideoParam) -> MfxStatus;
type FnEncodeInit = unsafe extern "C" fn(MfxSession, *mut MfxVideoParam) -> MfxStatus;
type FnEncodeReset = unsafe extern "C" fn(MfxSession, *mut MfxVideoParam) -> MfxStatus;
type FnEncodeGetVideoParam = unsafe extern "C" fn(MfxSession, *mut MfxVideoParam) -> MfxStatus;
type FnEncodeFrameAsync = unsafe extern "C" fn(
    MfxSession,
    *mut MfxEncodeCtrl,
    *mut MfxFrameSurface1,
    *mut MfxBitstream,
    *mut MfxSyncPoint,
) -> MfxStatus;
type FnSyncOperation = unsafe extern "C" fn(MfxSession, MfxSyncPoint, u32) -> MfxStatus;
type FnEncodeClose = unsafe extern "C" fn(MfxSession) -> MfxStatus;
type FnClose = unsafe extern "C" fn(MfxSession) -> MfxStatus;

struct OneVplApi {
    module: HMODULE,
    query_impls_desc: FnQueryImplsDescription,
    release_impl_desc: FnReleaseImplDescription,
    initialize: FnInitialize,
    query_version: FnQueryVersion,
    set_handle: FnSetHandle,
    set_frame_allocator: FnSetFrameAllocator,
    encode_query: FnEncodeQuery,
    encode_init: FnEncodeInit,
    encode_reset: FnEncodeReset,
    encode_get_video_param: FnEncodeGetVideoParam,
    encode_frame_async: FnEncodeFrameAsync,
    sync_operation: FnSyncOperation,
    encode_close: FnEncodeClose,
    close: FnClose,
}

unsafe impl Send for OneVplApi {}

impl Drop for OneVplApi {
    fn drop(&mut self) {
        if !self.module.is_invalid() {
            unsafe {
                let _ = FreeLibrary(self.module);
            }
        }
    }
}

unsafe fn load_sym<T>(module: HMODULE, name: &[u8]) -> Result<T, String> {
    let addr = GetProcAddress(module, PCSTR(name.as_ptr()));
    let Some(f) = addr else {
        let label = std::str::from_utf8(&name[..name.len().saturating_sub(1)]).unwrap_or("?");
        return Err(format!("libmfx64-gen.dll 缺少 Runtime 导出符号 {label}"));
    };
    Ok(std::mem::transmute_copy(&f))
}

impl OneVplApi {
    fn load_for_device(dev: &ID3D11Device) -> Result<Self, String> {
        let desc = adapter_desc_for_device(dev)?;
        if desc.VendorId != INTEL_VENDOR_ID {
            return Err(format!(
                "非 Intel GPU 适配器 (VendorId=0x{:04x})",
                desc.VendorId
            ));
        }

        let module = if let Some(trusted_dll) =
            resolve_trusted_vpl_dll_for_adapter(desc.AdapterLuid, desc.DeviceId)
        {
            let wide = to_wide_null(trusted_dll.as_os_str());
            unsafe {
                LoadLibraryExW(
                    PCWSTR(wide.as_ptr()),
                    None,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            }
            .map_err(|e| format!("LoadLibraryExW({}) 失败: {e}", trusted_dll.display()))?
        } else {
            // 备选仅允许受信任的 System32 目录，严禁扫描 CWD 或 PATH
            let sys_name = to_wide_null(std::ffi::OsStr::new("libmfx64-gen.dll"));
            unsafe {
                LoadLibraryExW(
                    PCWSTR(sys_name.as_ptr()),
                    None,
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            }
            .map_err(|e| format!("System32 未找到 libmfx64-gen.dll: {e}"))?
        };

        let api = unsafe {
            Self {
                module,
                query_impls_desc: load_sym(module, b"MFXQueryImplsDescription\0")?,
                release_impl_desc: load_sym(module, b"MFXReleaseImplDescription\0")?,
                initialize: load_sym(module, b"MFXInitialize\0")?,
                query_version: load_sym(module, b"MFXQueryVersion\0")?,
                set_handle: load_sym(module, b"MFXVideoCORE_SetHandle\0")?,
                set_frame_allocator: load_sym(module, b"MFXVideoCORE_SetFrameAllocator\0")?,
                encode_query: load_sym(module, b"MFXVideoENCODE_Query\0")?,
                encode_init: load_sym(module, b"MFXVideoENCODE_Init\0")?,
                encode_reset: load_sym(module, b"MFXVideoENCODE_Reset\0")?,
                encode_get_video_param: load_sym(module, b"MFXVideoENCODE_GetVideoParam\0")?,
                encode_frame_async: load_sym(module, b"MFXVideoENCODE_EncodeFrameAsync\0")?,
                sync_operation: load_sym(module, b"MFXVideoCORE_SyncOperation\0")?,
                encode_close: load_sym(module, b"MFXVideoENCODE_Close\0")?,
                close: load_sym(module, b"MFXClose\0")?,
            }
        };

        // 验证 API 2.x Runtime 能力描述（并立即释放描述句柄）
        unsafe {
            let mut num_impls = 0u32;
            let descs = (api.query_impls_desc)(MFX_IMPLCAPS_IMPLDESCSTRUCTURE, &mut num_impls);
            if descs.is_null() || num_impls == 0 {
                return Err("MFXQueryImplsDescription 未返回任何 oneVPL 2.x 实现".into());
            }
            let mut api2_ok = false;
            for i in 0..(num_impls as usize) {
                let p = *descs.add(i);
                if !p.is_null() {
                    let hdr = &*(p as *const MfxImplDescriptionHeader);
                    if hdr.impl_type == MFX_IMPL_TYPE_HARDWARE
                        && hdr.api_version.major >= 2
                        && hdr.vendor_id == INTEL_VENDOR_ID
                    {
                        api2_ok = true;
                        break;
                    }
                }
            }
            let _ = (api.release_impl_desc)(descs as *mut c_void);
            if !api2_ok {
                return Err("libmfx64-gen.dll 未声明 Intel oneVPL API 2.x 硬件实现".into());
            }
        }
        Ok(api)
    }
}

pub(crate) fn is_intel_d3d11_device(dev: &ID3D11Device) -> bool {
    adapter_desc_for_device(dev).is_ok_and(|d| d.VendorId == INTEL_VENDOR_ID)
}

fn adapter_desc_for_device(dev: &ID3D11Device) -> Result<DXGI_ADAPTER_DESC, String> {
    let dxgi_dev: IDXGIDevice = dev
        .cast()
        .map_err(|e| format!("QueryInterface IDXGIDevice 失败: {e}"))?;
    let adapter = unsafe { dxgi_dev.GetAdapter() }
        .map_err(|e| format!("IDXGIDevice::GetAdapter 失败: {e}"))?;
    unsafe { adapter.GetDesc() }.map_err(|e| format!("IDXGIAdapter::GetDesc 失败: {e}"))
}

fn to_wide_null(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn normalize_windows_path(p: &Path) -> Option<String> {
    let canon = std::fs::canonicalize(p).ok()?;
    let raw = canon.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    Some(stripped.replace('/', "\\").to_ascii_lowercase())
}

fn verify_driver_store_vpl_dll(dir: &Path) -> Option<PathBuf> {
    let sys_root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("WINDIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let expected_root = sys_root
        .join("System32")
        .join("DriverStore")
        .join("FileRepository");
    let expected_prefix = normalize_windows_path(&expected_root)?;
    let expected_prefix_slash = if expected_prefix.ends_with('\\') {
        expected_prefix
    } else {
        format!("{expected_prefix}\\")
    };

    let dll_path = dir.join("libmfx64-gen.dll");
    let norm_dll = normalize_windows_path(&dll_path)?;
    if !norm_dll.starts_with(&expected_prefix_slash) {
        return None;
    }
    if !dll_path.is_file() {
        return None;
    }
    let canon = std::fs::canonicalize(&dll_path).ok()?;
    let raw = canon.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    Some(PathBuf::from(stripped))
}

fn read_reg_string(hkey: HKEY, value_name: &str) -> Option<String> {
    let name_w = to_wide_null(std::ffi::OsStr::new(value_name));
    let mut ty = REG_VALUE_TYPE(0);
    let mut byte_len = 0u32;
    let st = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut ty),
            None,
            Some(&mut byte_len),
        )
    };
    if st.0 != 0 || byte_len < 2 || (ty != REG_SZ && ty != REG_EXPAND_SZ) {
        return None;
    }
    let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
    let st2 = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut byte_len),
        )
    };
    if st2.0 != 0 {
        return None;
    }
    let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = std::ffi::OsString::from_wide(&buf[..nul])
        .to_string_lossy()
        .trim()
        .to_string();
    (!s.is_empty()).then_some(s)
}

fn query_vpl_dir_via_adapter_luid(luid: LUID) -> Option<PathBuf> {
    unsafe {
        let mut req = DISPLAYCONFIG_ADAPTER_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
                size: size_of::<DISPLAYCONFIG_ADAPTER_NAME>() as u32,
                adapterId: luid,
                id: 0,
            },
            adapterDevicePath: [0u16; 128],
        };
        if DisplayConfigGetDeviceInfo(&mut req.header) != 0 {
            return None;
        }
        let nul = req
            .adapterDevicePath
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(req.adapterDevicePath.len());
        if nul == 0 {
            return None;
        }

        let dev_info = SetupDiCreateDeviceInfoList(None, None).ok()?;
        let res = (|| -> Option<PathBuf> {
            let mut iface_data = SP_DEVICE_INTERFACE_DATA {
                cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            SetupDiOpenDeviceInterfaceW(
                dev_info,
                PCWSTR(req.adapterDevicePath.as_ptr()),
                0,
                Some(&mut iface_data),
            )
            .ok()?;

            let mut required = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                None,
                0,
                Some(&mut required),
                None,
            );
            if required < size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 {
                return None;
            }
            let mut detail_buf = vec![0u8; required as usize];
            let detail_ptr = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail_ptr).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            let mut dev_data = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                Some(detail_ptr),
                required,
                None,
                Some(&mut dev_data),
            )
            .ok()?;

            let hkey = SetupDiOpenDevRegKey(
                dev_info,
                &dev_data,
                DICS_FLAG_GLOBAL.0,
                0,
                DIREG_DRV,
                KEY_READ.0,
            )
            .ok()?;
            let dir = read_reg_string(hkey, "DriverStorePathForVPL").map(PathBuf::from);
            let _ = RegCloseKey(hkey);
            dir
        })();
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
        res
    }
}

fn query_vpl_dir_via_pci_device_id(device_id: u32) -> Option<PathBuf> {
    let needle = format!("ven_8086&dev_{device_id:04x}");
    unsafe {
        let dev_info =
            SetupDiGetClassDevsW(Some(&GUID_DEVCLASS_DISPLAY), None, None, DIGCF_PRESENT).ok()?;
        let res = (|| -> Option<PathBuf> {
            let mut idx = 0u32;
            loop {
                let mut dev_data = SP_DEVINFO_DATA {
                    cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                    ..Default::default()
                };
                if SetupDiEnumDeviceInfo(dev_info, idx, &mut dev_data).is_err() {
                    break;
                }
                idx += 1;
                let mut buf = vec![0u8; 2048];
                let mut needed = 0u32;
                if SetupDiGetDeviceRegistryPropertyW(
                    dev_info,
                    &dev_data,
                    SPDRP_HARDWAREID,
                    None,
                    Some(&mut buf),
                    Some(&mut needed),
                )
                .is_err()
                {
                    continue;
                }
                let u16s: Vec<u16> = buf[..(needed as usize).min(buf.len())]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c))
                    .collect();
                let hw_str = std::ffi::OsString::from_wide(&u16s)
                    .to_string_lossy()
                    .to_ascii_lowercase();
                if !hw_str.contains(&needle) {
                    continue;
                }
                if let Ok(hkey) = SetupDiOpenDevRegKey(
                    dev_info,
                    &dev_data,
                    DICS_FLAG_GLOBAL.0,
                    0,
                    DIREG_DRV,
                    KEY_READ.0,
                ) {
                    let dir = read_reg_string(hkey, "DriverStorePathForVPL").map(PathBuf::from);
                    let _ = RegCloseKey(hkey);
                    if dir.is_some() {
                        return dir;
                    }
                }
            }
            None
        })();
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
        res
    }
}

fn resolve_trusted_vpl_dll_for_adapter(luid: LUID, device_id: u32) -> Option<PathBuf> {
    if let Some(dir) = query_vpl_dir_via_adapter_luid(luid) {
        if let Some(dll) = verify_driver_store_vpl_dll(&dir) {
            return Some(dll);
        }
    }
    if let Some(dir) = query_vpl_dir_via_pci_device_id(device_id) {
        if let Some(dll) = verify_driver_store_vpl_dll(&dir) {
            return Some(dll);
        }
    }
    None
}

// ---- D3D11 External Frame Allocator (serves both encoder-internal textures & external capture Surfaces) ----
struct AllocatorPool {
    device: ID3D11Device,
    // Internal surfaces allocated on behalf of MFXVideoENCODE_Init (keyed by alloc_id/ptr)
    internal_batches: Mutex<HashMap<usize, Vec<InternalTexEntry>>>,
}

struct InternalTexEntry {
    _tex: ID3D11Texture2D,
    _hdl_pair: Box<MfxHdlPair>,
}

fn dxgi_format_from_mfx_fourcc(fcc: u32) -> Option<DXGI_FORMAT> {
    match fcc {
        MFX_FOURCC_NV12 => Some(DXGI_FORMAT_NV12),
        MFX_FOURCC_P010 => Some(DXGI_FORMAT_P010),
        MFX_FOURCC_AYUV => Some(DXGI_FORMAT_AYUV),
        MFX_FOURCC_Y410 => Some(DXGI_FORMAT_Y410),
        _ => None,
    }
}

unsafe extern "C" fn alloc_frames(
    pthis: MfxHdl,
    request: *mut MfxFrameAllocRequest,
    response: *mut MfxFrameAllocResponse,
) -> MfxStatus {
    if pthis.is_null() || request.is_null() || response.is_null() {
        return MFX_ERR_UNKNOWN;
    }
    let pool = &*(pthis as *const AllocatorPool);
    let req = &*request;
    let Some(fmt) = dxgi_format_from_mfx_fourcc(req.info.fourcc) else {
        return MFX_ERR_UNSUPPORTED;
    };
    let count = req.num_frame_suggested.max(req.num_frame_min).max(1) as usize;
    let bind_flags = if fmt == DXGI_FORMAT_Y410 {
        D3D11_BIND_SHADER_RESOURCE.0 as u32
    } else if fmt == DXGI_FORMAT_NV12 || fmt == DXGI_FORMAT_P010 {
        (D3D11_BIND_DECODER.0 | D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32
    } else {
        (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32
    };
    let mut entries = Vec::with_capacity(count);
    let mut mids: Vec<MfxMemId> = Vec::with_capacity(count);
    for _ in 0..count {
        let mut desc = D3D11_TEXTURE2D_DESC {
            Width: u32::from(req.info.width.max(16)),
            Height: u32::from(req.info.height.max(16)),
            MipLevels: 1,
            ArraySize: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind_flags,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex_opt = None;
        if pool
            .device
            .CreateTexture2D(&desc, None, Some(&mut tex_opt))
            .is_err()
        {
            desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
            if pool
                .device
                .CreateTexture2D(&desc, None, Some(&mut tex_opt))
                .is_err()
            {
                return MFX_ERR_UNKNOWN;
            }
        }
        let Some(tex) = tex_opt else {
            return MFX_ERR_UNKNOWN;
        };
        let mut hdl_pair = Box::new(MfxHdlPair {
            first: tex.as_raw(),
            second: ptr::null_mut(),
        });
        let mid = (&mut *hdl_pair as *mut MfxHdlPair) as MfxMemId;
        mids.push(mid);
        entries.push(InternalTexEntry {
            _tex: tex,
            _hdl_pair: hdl_pair,
        });
    }
    let mids_boxed = mids.into_boxed_slice();
    let mids_ptr = Box::into_raw(mids_boxed) as *mut MfxMemId;
    pool.internal_batches
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(mids_ptr as usize, entries);
    (*response).alloc_id = req.alloc_id;
    (*response).mids = mids_ptr;
    (*response).num_frame_actual = count as u16;
    MFX_ERR_NONE
}

unsafe extern "C" fn lock_frame(
    _pthis: MfxHdl,
    _mid: MfxMemId,
    _ptr: *mut MfxFrameData,
) -> MfxStatus {
    MFX_ERR_UNSUPPORTED
}

unsafe extern "C" fn unlock_frame(
    _pthis: MfxHdl,
    _mid: MfxMemId,
    _ptr: *mut MfxFrameData,
) -> MfxStatus {
    MFX_ERR_UNSUPPORTED
}

unsafe extern "C" fn get_frame_hdl(_pthis: MfxHdl, mid: MfxMemId, handle: *mut MfxHdl) -> MfxStatus {
    if mid.is_null() || handle.is_null() {
        return MFX_ERR_UNKNOWN;
    }
    let pair = &*(mid as *const MfxHdlPair);
    let out_pair = &mut *(handle as *mut MfxHdlPair);
    *out_pair = *pair;
    MFX_ERR_NONE
}

unsafe extern "C" fn free_frames(pthis: MfxHdl, response: *mut MfxFrameAllocResponse) -> MfxStatus {
    if pthis.is_null() || response.is_null() {
        return MFX_ERR_NONE;
    }
    let pool = &*(pthis as *const AllocatorPool);
    let mids_ptr = (*response).mids;
    let count = (*response).num_frame_actual as usize;
    if !mids_ptr.is_null() {
        pool.internal_batches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(mids_ptr as usize));
        let slice_ptr = ptr::slice_from_raw_parts_mut(mids_ptr, count);
        let _ = Box::from_raw(slice_ptr);
        (*response).mids = ptr::null_mut();
        (*response).num_frame_actual = 0;
    }
    MFX_ERR_NONE
}

// ---- Pinned input surface slot (decouples Data.Locked == 0 from SyncOperation, §6.2.3) ----
struct PinnedInputSlot {
    id: u64,
    mfx_surface: Box<MfxFrameSurface1>,
    _hdl_pair: Box<MfxHdlPair>,
    surface: Arc<Surface>,
    output_done: bool,
    submitted_at: Instant,
}

struct PendingOutput {
    syncp: MfxSyncPoint,
    bs_buf: Box<[u8]>,
    bs: Box<MfxBitstream>,
    pts_us: u64,
    input_slot_id: u64,
    submitted_at: Instant,
}

/// Intel oneVPL（`libmfx64-gen.dll`）D3D11 零拷贝硬件编码器（实现 `VideoEncoderBackend`）。
pub(crate) struct OneVplHardwareEncoder {
    api: OneVplApi,
    session: MfxSession,
    _allocator_pool: Box<AllocatorPool>,
    _allocator_vtbl: Box<MfxFrameAllocator>,
    _vsi: Box<MfxExtVideoSignalInfo>,
    _ext_ptrs: Box<[*mut MfxExtBuffer; 1]>,
    params: MfxVideoParam,
    codec: WinCodecKind,
    color_space: WinColorSpace,
    input_format: GpuInputFormat,
    visible_w: u32,
    visible_h: u32,
    coded_w: u32,
    coded_h: u32,
    async_depth: usize,
    _fps: u32,
    applied_bitrate_bps: u32,
    max_bitrate_bps: u32,
    vbv_bytes: u32,
    force_idr: bool,
    verify_next_idr_sps: bool,
    retired_broken: bool,
    next_slot_id: u64,
    tracked_inputs: Vec<PinnedInputSlot>,
    pending_outputs: VecDeque<PendingOutput>,
    bs_buf_pool: Vec<Box<[u8]>>,
    stream: EncoderStream,
    last_output_pts: Option<u64>,
    d3d_device_raw: usize,
}

unsafe impl Send for OneVplHardwareEncoder {}

impl Drop for OneVplHardwareEncoder {
    fn drop(&mut self) {
        unsafe {
            if !self.session.is_null() {
                let _ = (self.api.encode_close)(self.session);
                let _ = (self.api.close)(self.session);
                self.session = ptr::null_mut();
            }
        }
        // Only after MFXVideoENCODE_Close + MFXClose are tracked input surfaces & allocator textures released.
        self.pending_outputs.clear();
        self.tracked_inputs.clear();
    }
}

fn align16(v: u32) -> u32 {
    (v.max(16) + 15) & !15
}

#[allow(clippy::too_many_arguments)]
fn build_video_param(
    codec: WinCodecKind,
    visible_w: u32,
    visible_h: u32,
    coded_w: u32,
    coded_h: u32,
    fps: u32,
    bitrate_bps: u32,
    max_bitrate_bps: u32,
    vbv_bytes: u32,
    ext_ptrs: *mut *mut MfxExtBuffer,
    use_explicit_level: bool,
) -> Result<(MfxVideoParam, GpuInputFormat), String> {
    let (fourcc_code, chroma, bit_depth, shift, profile, input_fmt) = match codec {
        WinCodecKind::Hevc10BitMain10 => (
            MFX_FOURCC_P010,
            MFX_CHROMAFORMAT_YUV420,
            10u16,
            1u16,
            MFX_PROFILE_HEVC_MAIN10,
            GpuInputFormat::P010,
        ),
        WinCodecKind::Hevc8Bit444 => (
            MFX_FOURCC_AYUV,
            MFX_CHROMAFORMAT_YUV444,
            8u16,
            0u16,
            MFX_PROFILE_HEVC_REXT,
            GpuInputFormat::Ayuv,
        ),
        WinCodecKind::Hevc10Bit444 => (
            MFX_FOURCC_Y410,
            MFX_CHROMAFORMAT_YUV444,
            10u16,
            0u16,
            MFX_PROFILE_HEVC_REXT,
            GpuInputFormat::Y410,
        ),
        _ => return Err(format!("oneVPL 编码后端不用于 {codec:?}")),
    };

    let mut param = MfxVideoParam {
        // AsyncDepth=1 消除 VPL 内部 1 帧攒批，确保静态桌面首帧提交即出 IDR（零 1 帧尾延迟）
        async_depth: 1,
        io_pattern: MFX_IOPATTERN_IN_VIDEO_MEMORY,
        ..Default::default()
    };
    param.mfx.codec_id = MFX_CODEC_HEVC;
    param.mfx.codec_profile = profile;
    param.mfx.low_power = MFX_CODINGOPTION_ON;
    param.mfx.target_usage = MFX_TARGETUSAGE_BEST_SPEED;
    param.mfx.gop_ref_dist = 1; // 0 B-frames
    param.mfx.gop_pic_size = (fps.saturating_mul(5)).min(u16::MAX as u32) as u16;
    param.mfx.gop_opt_flag = MFX_GOP_CLOSED | MFX_GOP_STRICT;
    param.mfx.idr_interval = 1; // Every I-frame in HEVC is an IDR
    param.mfx.num_ref_frame = 1;
    param.mfx.rate_control_method = MFX_RATECONTROL_VBR;
    param.mfx.brc_param_multiplier = BRC_MULTIPLIER;

    let mult = u32::from(BRC_MULTIPLIER);
    let target_kbps = (bitrate_bps / 1000).div_ceil(mult).clamp(1, u16::MAX as u32) as u16;
    let max_kbps = (max_bitrate_bps / 1000)
        .div_ceil(mult)
        .clamp(u32::from(target_kbps), u16::MAX as u32) as u16;
    let buf_kb = (vbv_bytes / 1000).div_ceil(mult).clamp(1, u16::MAX as u32) as u16;
    param.mfx.target_kbps = target_kbps;
    param.mfx.max_kbps = max_kbps;
    param.mfx.buffer_size_in_kb = buf_kb;
    param.mfx.initial_delay_in_kb = (buf_kb / 2).max(1);

    if use_explicit_level {
        let high_tier = (u64::from(coded_w) * u64::from(coded_h) > 2560 * 1440 && fps > 120)
            || max_bitrate_bps > 120_000_000;
        if high_tier {
            let level = if max_bitrate_bps > 240_000_000 {
                MFX_LEVEL_HEVC_62
            } else {
                MFX_LEVEL_HEVC_61
            };
            param.mfx.codec_level = level | MFX_TIER_HEVC_HIGH;
        } else if u64::from(coded_w) * u64::from(coded_h) >= 3840 * 2160 {
            param.mfx.codec_level = MFX_LEVEL_HEVC_51 | MFX_TIER_HEVC_HIGH;
        }
    }

    param.mfx.frame_info = MfxFrameInfo {
        fourcc: fourcc_code,
        width: coded_w as u16,
        height: coded_h as u16,
        crop_x: 0,
        crop_y: 0,
        crop_w: visible_w as u16,
        crop_h: visible_h as u16,
        frame_rate_ext_n: fps,
        frame_rate_ext_d: 1,
        aspect_ratio_w: 1,
        aspect_ratio_h: 1,
        pic_struct: MFX_PICSTRUCT_PROGRESSIVE,
        chroma_format: chroma,
        bit_depth_luma: bit_depth,
        bit_depth_chroma: bit_depth,
        shift,
        ..Default::default()
    };

    param.ext_param = ext_ptrs;
    param.num_ext_param = 1;
    Ok((param, input_fmt))
}

impl OneVplHardwareEncoder {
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
        let api = OneVplApi::load_for_device(dev)?;
        let coded_w = align16(visible_w);
        let coded_h = align16(visible_h);
        let fps = fps.clamp(15, 240);
        let bitrate_bps = bitrate_bps.clamp(500_000, MAX_BITRATE_BPS);
        let auto_tier_peak = if fps > 60 { 180_000_000 } else { 75_000_000 };
        let requested_peak = if peak_bitrate_bps > 0 {
            peak_bitrate_bps
        } else {
            auto_tier_peak
        };
        let max_bitrate_bps = ((u64::from(bitrate_bps) * 15) / 10)
            .max(u64::from(requested_peak))
            .min(u64::from(MAX_BITRATE_BPS)) as u32;
        // 低延迟实时流 VBV（约 200ms 窗口，上限 8 MiB；且每次按 GetVideoParam 实测 BufferSizeInKB * Multiplier 兜底）
        let vbv_bytes = (max_bitrate_bps / 40).clamp(512 * 1024, 8 * 1024 * 1024);

        let mut session: MfxSession = ptr::null_mut();
        let init_par = MfxInitializationParam::default();
        let st = unsafe { (api.initialize)(init_par, &mut session) };
        if st < 0 || session.is_null() {
            return Err(format!("oneVPL MFXInitialize(D3D11) 失败 (status={st})"));
        }

        let mut ver = MfxVersion::default();
        let st_ver = unsafe { (api.query_version)(session, &mut ver) };
        if st_ver < 0 || ver.major < 2 {
            unsafe {
                let _ = (api.close)(session);
            }
            return Err(format!("oneVPL 会话版本不满足 2.x (ver={ver:?})"));
        }

        let mut allocator_pool = Box::new(AllocatorPool {
            device: dev.clone(),
            internal_batches: Mutex::new(HashMap::new()),
        });
        let mut allocator_vtbl = Box::new(MfxFrameAllocator {
            reserved: [0; 4],
            pthis: (&mut *allocator_pool as *mut AllocatorPool) as MfxHdl,
            alloc: alloc_frames,
            lock: lock_frame,
            unlock: unlock_frame,
            get_hdl: get_frame_hdl,
            free: free_frames,
        });

        let st_hdl = unsafe { (api.set_handle)(session, MFX_HANDLE_D3D11_DEVICE, dev.as_raw()) };
        if st_hdl < 0 {
            unsafe {
                let _ = (api.close)(session);
            }
            return Err(format!("oneVPL SetHandle(D3D11) 失败 (status={st_hdl})"));
        }
        let st_alloc = unsafe { (api.set_frame_allocator)(session, &mut *allocator_vtbl) };
        if st_alloc < 0 {
            unsafe {
                let _ = (api.close)(session);
            }
            return Err(format!("oneVPL SetFrameAllocator 失败 (status={st_alloc})"));
        }

        let mut vsi = Box::new(match color_space {
            WinColorSpace::Hdr10PqBt2020 => MfxExtVideoSignalInfo {
                header: MfxExtBuffer {
                    buffer_id: MFX_EXTBUFF_VIDEO_SIGNAL_INFO,
                    buffer_sz: size_of::<MfxExtVideoSignalInfo>() as u32,
                },
                video_format: 5, // Unspecified
                video_full_range: 0,
                colour_description_present: 1,
                colour_primaries: 9,         // BT.2020
                transfer_characteristics: 16, // ST.2084 PQ
                matrix_coefficients: 9,      // BT.2020 NCL
                reserved: [0; 3],
            },
            WinColorSpace::SdrBt709 => MfxExtVideoSignalInfo {
                header: MfxExtBuffer {
                    buffer_id: MFX_EXTBUFF_VIDEO_SIGNAL_INFO,
                    buffer_sz: size_of::<MfxExtVideoSignalInfo>() as u32,
                },
                video_format: 5,
                video_full_range: 0,
                colour_description_present: 1,
                colour_primaries: 1,         // BT.709
                transfer_characteristics: 1, // BT.709
                matrix_coefficients: 1,      // BT.709
                reserved: [0; 3],
            },
        });
        let mut ext_ptrs = Box::new([(&mut *vsi as *mut MfxExtVideoSignalInfo) as *mut MfxExtBuffer]);

        let (mut params, input_format) = build_video_param(
            codec,
            visible_w,
            visible_h,
            coded_w,
            coded_h,
            fps,
            bitrate_bps,
            max_bitrate_bps,
            vbv_bytes,
            ext_ptrs.as_mut_ptr(),
            true,
        )?;

        let mut st_init = unsafe { (api.encode_init)(session, &mut params) };
        if st_init < 0 {
            // 部分驱动偏好内部自动选级，回退到 CodecLevel=0 重试一次
            let (mut fallback_params, _) = build_video_param(
                codec,
                visible_w,
                visible_h,
                coded_w,
                coded_h,
                fps,
                bitrate_bps,
                max_bitrate_bps,
                vbv_bytes,
                ext_ptrs.as_mut_ptr(),
                false,
            )?;
            let mut queried = fallback_params;
            let _ = unsafe { (api.encode_query)(session, &mut fallback_params, &mut queried) };
            // 保留我们的关键位深/色度/低延迟设定，不被 Query 悄悄降级
            queried.mfx.frame_info.fourcc = fallback_params.mfx.frame_info.fourcc;
            queried.mfx.frame_info.chroma_format = fallback_params.mfx.frame_info.chroma_format;
            queried.mfx.frame_info.bit_depth_luma = fallback_params.mfx.frame_info.bit_depth_luma;
            queried.mfx.frame_info.bit_depth_chroma =
                fallback_params.mfx.frame_info.bit_depth_chroma;
            queried.mfx.codec_profile = fallback_params.mfx.codec_profile;
            st_init = unsafe { (api.encode_init)(session, &mut queried) };
            if st_init < 0 {
                unsafe {
                    let _ = (api.close)(session);
                }
                return Err(format!(
                    "oneVPL MFXVideoENCODE_Init({codec:?}, {coded_w}x{coded_h}@{fps}) 失败 (status={st_init})"
                ));
            }
            params = queried;
        }

        // 回读真实生效参数，核实码率乘数与色度/位深未被静默改写
        let mut actual = MfxVideoParam {
            ext_param: ext_ptrs.as_mut_ptr(),
            num_ext_param: 1,
            ..Default::default()
        };
        let st_get = unsafe { (api.encode_get_video_param)(session, &mut actual) };
        if st_get < 0 {
            unsafe {
                let _ = (api.encode_close)(session);
                let _ = (api.close)(session);
            }
            return Err(format!("oneVPL GetVideoParam 失败 (status={st_get})"));
        }
        if actual.mfx.frame_info.chroma_format != params.mfx.frame_info.chroma_format
            || actual.mfx.frame_info.bit_depth_luma != params.mfx.frame_info.bit_depth_luma
        {
            unsafe {
                let _ = (api.encode_close)(session);
                let _ = (api.close)(session);
            }
            return Err(format!(
                "oneVPL 编码器静默降级了色度或位深: 期望 ({}, {}), 实测 ({}, {})",
                params.mfx.frame_info.chroma_format,
                params.mfx.frame_info.bit_depth_luma,
                actual.mfx.frame_info.chroma_format,
                actual.mfx.frame_info.bit_depth_luma,
            ));
        }
        params = actual;
        params.ext_param = ext_ptrs.as_mut_ptr();
        params.num_ext_param = 1;
        let effective_async_depth = usize::from(params.async_depth.max(1)).min(MAX_INFLIGHT);

        Ok(Self {
            api,
            session,
            _allocator_pool: allocator_pool,
            _allocator_vtbl: allocator_vtbl,
            _vsi: vsi,
            _ext_ptrs: ext_ptrs,
            params,
            codec,
            color_space,
            input_format,
            visible_w,
            visible_h,
            coded_w,
            coded_h,
            async_depth: effective_async_depth,
            _fps: fps,
            applied_bitrate_bps: bitrate_bps,
            max_bitrate_bps,
            vbv_bytes,
            force_idr: true,
            verify_next_idr_sps: true,
            retired_broken: false,
            next_slot_id: 1,
            tracked_inputs: Vec::with_capacity(MAX_INFLIGHT * 2),
            pending_outputs: VecDeque::with_capacity(MAX_INFLIGHT),
            bs_buf_pool: Vec::with_capacity(MAX_INFLIGHT + 2),
            stream: EncoderStream::default(),
            last_output_pts: None,
            d3d_device_raw: dev.as_raw() as usize,
        })
    }

    fn required_bitstream_cap(&self) -> usize {
        let mult = usize::from(self.params.mfx.brc_param_multiplier.max(1));
        let param_bytes = usize::from(self.params.mfx.buffer_size_in_kb)
            .saturating_mul(1000)
            .saturating_mul(mult);
        // 留出 64 KiB 安全余量，保证永不触发 MFX_ERR_NOT_ENOUGH_BUFFER (-5)
        param_bytes.saturating_add(64 * 1024).max(MIN_BITSTREAM_CAP_BYTES)
    }

    fn take_bitstream_buf(&mut self) -> Box<[u8]> {
        let needed = self.required_bitstream_cap();
        while let Some(buf) = self.bs_buf_pool.pop() {
            if buf.len() >= needed {
                return buf;
            }
        }
        vec![0u8; needed].into_boxed_slice()
    }

    fn return_bitstream_buf(&mut self, buf: Box<[u8]>) {
        if self.bs_buf_pool.len() < MAX_INFLIGHT + 2 && buf.len() >= self.required_bitstream_cap() {
            self.bs_buf_pool.push(buf);
        }
    }

    fn reap_inputs(&mut self) -> Result<(), String> {
        let mut idx = 0;
        while idx < self.tracked_inputs.len() {
            let slot = &self.tracked_inputs[idx];
            let locked = unsafe { ptr::read_volatile(&slot.mfx_surface.data.locked) };
            let can_drop = if locked == 0 && slot.output_done {
                slot.surface.poll_gpu_complete()?
            } else {
                false
            };
            if can_drop {
                self.tracked_inputs.swap_remove(idx);
            } else {
                if slot.submitted_at.elapsed() >= WATCHDOG * 2 {
                    self.retired_broken = true;
                    return Err("oneVPL 输入表面长期未解锁，隔离当前编码器代次".into());
                }
                idx += 1;
            }
        }
        Ok(())
    }

    fn finalize_bitstream(
        &mut self,
        bs: &MfxBitstream,
        bs_buf: &[u8],
        fallback_pts_us: u64,
    ) -> Result<Option<EncodedPacket>, String> {
        let off = bs.data_offset as usize;
        let len = bs.data_length as usize;
        if len == 0 || off.saturating_add(len) > bs_buf.len() {
            return Ok(None);
        }
        let raw = bs_buf[off..off + len].to_vec();
        let Some((is_idr, bytes)) = self.stream.packet(self.codec, raw)? else {
            return Ok(None);
        };
        if is_idr && self.verify_next_idr_sps {
            let sps = parse_hevc_sps_from_annex_b(&bytes)
                .ok_or("oneVPL 首帧 IDR 缺少可解析 HEVC SPS")?;
            if !sps.matches_target(self.codec, self.color_space) {
                self.retired_broken = true;
                return Err(format!(
                    "oneVPL SPS/VUI 与协商配置不符: 期望 ({:?}, {:?}), 实测 {:?}",
                    self.codec, self.color_space, sps
                ));
            }
            self.verify_next_idr_sps = false;
        }
        let pts = if self.last_output_pts.is_some_and(|last| fallback_pts_us <= last) {
            self.last_output_pts.unwrap().saturating_add(1)
        } else {
            fallback_pts_us
        };
        self.last_output_pts = Some(pts);
        Ok(Some(EncodedPacket {
            capture_gen: 0,
            is_idr,
            pts_us: pts,
            codec: self.codec,
            coded_width: self.coded_w as u16,
            coded_height: self.coded_h as u16,
            visible_width: self.visible_w as u16,
            visible_height: self.visible_h as u16,
            annex_b: Bytes::from(bytes),
        }))
    }
}

impl VideoEncoderBackend for OneVplHardwareEncoder {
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
            && self.pending_outputs.len() < self.async_depth
            && self.tracked_inputs.len() < self.async_depth + 2
    }

    fn in_flight(&self) -> usize {
        self.pending_outputs.len()
    }

    fn has_reapable(&self) -> bool {
        !self.pending_outputs.is_empty() || !self.tracked_inputs.is_empty()
    }

    fn needs_poll(&self) -> bool {
        !self.pending_outputs.is_empty() || !self.tracked_inputs.is_empty()
    }

    fn deadline(&self) -> Option<Instant> {
        self.pending_outputs
            .front()
            .map(|p| p.submitted_at + WATCHDOG)
    }

    fn request_keyframe(&mut self) {
        self.force_idr = true;
    }

    fn set_bitrate(&mut self, bitrate_bps: u32) -> bool {
        if self.retired_broken {
            return false;
        }
        let clamped = bitrate_bps.clamp(500_000, MAX_BITRATE_BPS);
        let mult = u32::from(self.params.mfx.brc_param_multiplier.max(1));
        let mut next = self.params;
        let target_kbps = (clamped / 1000).div_ceil(mult).clamp(1, u16::MAX as u32) as u16;
        let max_bps = self.max_bitrate_bps.max((u64::from(clamped) * 15 / 10).min(u64::from(MAX_BITRATE_BPS)) as u32);
        let max_kbps = (max_bps / 1000)
            .div_ceil(mult)
            .clamp(u32::from(target_kbps), u16::MAX as u32) as u16;
        let buf_kb = (self.vbv_bytes / 1000)
            .div_ceil(mult)
            .clamp(1, u16::MAX as u32) as u16;
        next.mfx.target_kbps = target_kbps;
        next.mfx.max_kbps = max_kbps;
        next.mfx.buffer_size_in_kb = buf_kb;
        next.mfx.initial_delay_in_kb = (buf_kb / 2).max(1);
        next.ext_param = self._ext_ptrs.as_mut_ptr();
        next.num_ext_param = 1;

        let st = unsafe { (self.api.encode_reset)(self.session, &mut next) };
        if st < 0 {
            // Reset 失败保持原生效值，绝不伪造成功（§6.2.2）
            return false;
        }
        let mut actual = MfxVideoParam {
            ext_param: self._ext_ptrs.as_mut_ptr(),
            num_ext_param: 1,
            ..Default::default()
        };
        if unsafe { (self.api.encode_get_video_param)(self.session, &mut actual) } >= 0 {
            self.params = actual;
            self.params.ext_param = self._ext_ptrs.as_mut_ptr();
            self.params.num_ext_param = 1;
        } else {
            self.params = next;
        }
        self.applied_bitrate_bps = clamped;
        self.max_bitrate_bps = max_bps;
        true
    }

    fn encode_surface(
        &mut self,
        surface: Arc<Surface>,
        pts_us: u64,
    ) -> Result<Vec<EncodedPacket>, String> {
        if self.retired_broken {
            return Err("oneVPL 编码器已隔离退役".into());
        }
        if surface.device().as_raw() as usize != self.d3d_device_raw {
            return Err("oneVPL 编码器与采集 D3D11 设备不一致".into());
        }
        self.reap_inputs()?;
        if !self.can_submit() {
            return Err("oneVPL 编码队列已满".into());
        }

        let mut hdl_pair = Box::new(MfxHdlPair {
            first: surface.texture.as_raw(),
            second: ptr::null_mut(),
        });
        let mid = (&mut *hdl_pair as *mut MfxHdlPair) as MfxMemId;

        let mut mfx_surface = Box::new(MfxFrameSurface1::default());
        mfx_surface.info = self.params.mfx.frame_info;
        mfx_surface.data.mem_type = MFX_MEMTYPE_EXTERNAL_FRAME
            | MFX_MEMTYPE_VIDEO_MEMORY_DECODER_TARGET
            | MFX_MEMTYPE_FROM_ENCODE;
        mfx_surface.data.mem_id = mid;
        // 90 kHz clock per MFX spec
        mfx_surface.data.time_stamp = pts_us.saturating_mul(9) / 100;

        let mut bs_buf = self.take_bitstream_buf();
        let mut bs = Box::new(MfxBitstream::default());
        bs.data = bs_buf.as_mut_ptr();
        bs.max_length = bs_buf.len() as u32;
        bs.codec_id = MFX_CODEC_HEVC;

        let mut ctrl = MfxEncodeCtrl::default();
        let ctrl_ptr = if self.force_idr {
            ctrl.frame_type = MFX_FRAMETYPE_I | MFX_FRAMETYPE_IDR | MFX_FRAMETYPE_REF;
            &mut ctrl as *mut MfxEncodeCtrl
        } else {
            ptr::null_mut()
        };

        let mut syncp: MfxSyncPoint = ptr::null_mut();
        let mut st = MFX_WRN_DEVICE_BUSY;
        for attempt in 0..8 {
            st = unsafe {
                (self.api.encode_frame_async)(
                    self.session,
                    ctrl_ptr,
                    &mut *mfx_surface,
                    &mut *bs,
                    &mut syncp,
                )
            };
            if st != MFX_WRN_DEVICE_BUSY {
                break;
            }
            if attempt < 4 {
                std::thread::yield_now();
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        let slot_id = self.next_slot_id;
        self.next_slot_id = self.next_slot_id.wrapping_add(1);
        let now = Instant::now();

        if st == MFX_ERR_MORE_DATA {
            // §6.2.3: MORE_DATA 下编码器可能已锁定输入表面，必须保留至 Data.Locked == 0 再归还
            self.return_bitstream_buf(bs_buf);
            self.force_idr = false;
            self.tracked_inputs.push(PinnedInputSlot {
                id: slot_id,
                mfx_surface,
                _hdl_pair: hdl_pair,
                surface,
                output_done: true,
                submitted_at: now,
            });
            return self.poll();
        }
        if st == MFX_ERR_MORE_BITSTREAM {
            self.return_bitstream_buf(bs_buf);
            return Err("oneVPL 输出码流缓冲不足".into());
        }
        if st < 0 {
            self.return_bitstream_buf(bs_buf);
            let locked = unsafe { ptr::read_volatile(&mfx_surface.data.locked) };
            if locked > 0 {
                self.tracked_inputs.push(PinnedInputSlot {
                    id: slot_id,
                    mfx_surface,
                    _hdl_pair: hdl_pair,
                    surface,
                    output_done: true,
                    submitted_at: now,
                });
            }
            return Err(format!("oneVPL EncodeFrameAsync 失败 (status={st})"));
        }

        self.force_idr = false;
        self.tracked_inputs.push(PinnedInputSlot {
            id: slot_id,
            mfx_surface,
            _hdl_pair: hdl_pair,
            surface,
            output_done: syncp.is_null(),
            submitted_at: now,
        });
        if !syncp.is_null() {
            self.pending_outputs.push_back(PendingOutput {
                syncp,
                bs_buf,
                bs,
                pts_us,
                input_slot_id: slot_id,
                submitted_at: now,
            });
        } else {
            self.return_bitstream_buf(bs_buf);
        }
        self.poll()
    }

    fn encode_cpu(
        &mut self,
        _frame: CpuFrameView<'_>,
        _pts_us: u64,
    ) -> Result<Vec<EncodedPacket>, String> {
        Err("oneVPL 高规格编码后端仅支持 D3D11 零拷贝表面输入".into())
    }

    fn poll(&mut self) -> Result<Vec<EncodedPacket>, String> {
        if self.retired_broken {
            return Err("oneVPL 编码器已隔离退役".into());
        }
        let mut ready = Vec::new();
        while let Some(front) = self.pending_outputs.front() {
            let st = unsafe { (self.api.sync_operation)(self.session, front.syncp, 0) };
            if st == MFX_WRN_IN_EXECUTION {
                if front.submitted_at.elapsed() >= WATCHDOG {
                    self.retired_broken = true;
                    return Err("oneVPL SyncOperation 超时，隔离当前编码器代次".into());
                }
                break;
            }
            let done = self.pending_outputs.pop_front().unwrap();
            if let Some(slot) = self
                .tracked_inputs
                .iter_mut()
                .find(|s| s.id == done.input_slot_id)
            {
                slot.output_done = true;
            }
            if st < 0 {
                self.return_bitstream_buf(done.bs_buf);
                self.retired_broken = true;
                return Err(format!("oneVPL SyncOperation 失败 (status={st})"));
            }
            let pkt_res = self.finalize_bitstream(&done.bs, &done.bs_buf, done.pts_us);
            self.return_bitstream_buf(done.bs_buf);
            if let Some(pkt) = pkt_res? {
                ready.push(pkt);
            }
        }
        self.reap_inputs()?;
        Ok(ready)
    }
}

/// 分层与分档真机探测（§6.2.4 & RD-036）：
/// 1. 校验 GPU 离线色彩转换着色器回读合规；
/// 2. 以 640×480 快速筛选，随后以目标 3840×2160 按 144 fps / 60 fps 依次试建并产出至少 1 张
///    经 HEVC SPS/VUI 解析核实的真实 IDR，返回最高实测通过帧率（`Some(144)` / `Some(60)` / `None`）。
pub fn probe_onevpl_encoder(codec: WinCodecKind, color: WinColorSpace) -> Option<u32> {
    let Ok((dev, ctx)) = crate::capture::create_d3d11_device() else {
        return None;
    };
    if !is_intel_d3d11_device(&dev) {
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
            crate::hdr_shader::HdrConvertMode::ScrgbToY410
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

    // 第 1 层：640×480 快速筛选
    if OneVplHardwareEncoder::new(codec, color, 640, 480, 60, 4_000_000, 12_000_000, &dev).is_err()
    {
        return None;
    }

    // 第 2 层：目标 3840×2160 按 144 fps -> 60 fps 依次实测真实 IDR + SPS/VUI
    let max_fps_cap = crate::capture::capture_fps_limit();
    let tiers: &[u32] = if max_fps_cap >= 144 { &[144, 60] } else { &[60] };
    tiers
        .iter()
        .find(|&&fps| {
            probe_onevpl_4k_tier(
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

fn probe_onevpl_4k_tier(
    dev: &ID3D11Device,
    ctx: &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    codec: WinCodecKind,
    color: WinColorSpace,
    dxgi_fmt: DXGI_FORMAT,
    bind_flags: u32,
    fps: u32,
) -> Result<(), String> {
    let peak = if fps > 60 { 180_000_000 } else { 75_000_000 };
    let mut enc =
        OneVplHardwareEncoder::new(codec, color, 3840, 2160, fps, 25_000_000, peak, dev)?;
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
    let mut submitted = 0usize;
    let mut non_idr_cnt = 0usize;
    let mut last_nal_types: Vec<u8> = Vec::new();
    while Instant::now() < deadline {
        for pkt in enc.poll()? {
            if pkt.is_idr {
                return Ok(());
            }
            non_idr_cnt += 1;
            if last_nal_types.is_empty() {
                let mut rest: &[u8] = &pkt.annex_b;
                while let Some(pos) = rest.windows(4).position(|w| w == [0, 0, 0, 1]) {
                    rest = &rest[pos + 4..];
                    if let Some(&b) = rest.first() {
                        last_nal_types.push((b >> 1) & 63);
                    }
                }
            }
        }
        // 核验单帧立即产出（静态桌面首帧不得因攒批卡死）
        if submitted < 1 && enc.can_submit() {
            for pkt in enc.encode_surface(surf.clone(), 16_666)? {
                if pkt.is_idr {
                    return Ok(());
                }
                non_idr_cnt += 1;
            }
            submitted += 1;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    Err(format!(
        "oneVPL {codec:?} 4K@{fps} 未在时限内产出合格 IDR (sub={submitted} inflight={} tracked={} non_idr={non_idr_cnt} nals={last_nal_types:?})",
        enc.in_flight(),
        enc.tracked_inputs.len()
    ))
}

#[cfg(test)]
mod hw_diag_tests {
    use super::*;
    use crate::hdr_shader::{HdrConvertMode, HdrShaderPipeline};

    #[test]
    #[ignore]
    fn onevpl_arc_main10_and_444_4k_probe() {
        let (dev, ctx) = crate::capture::create_d3d11_device().expect("D3D11");
        let desc = adapter_desc_for_device(&dev).expect("adapter desc");
        let vpl_dll = resolve_trusted_vpl_dll_for_adapter(desc.AdapterLuid, desc.DeviceId);
        let api_res = OneVplApi::load_for_device(&dev).map(|_| "ok");
        println!(
            "ONEVPL_ADAPTER vendor=0x{:04x} dev=0x{:04x} dll={:?} api={:?}",
            desc.VendorId, desc.DeviceId, vpl_dll, api_res
        );
        for (tag, c, col, cm) in [
            ("main10", WinCodecKind::Hevc10BitMain10, WinColorSpace::Hdr10PqBt2020, HdrConvertMode::ScrgbToP010),
            ("c444_8", WinCodecKind::Hevc8Bit444, WinColorSpace::SdrBt709, HdrConvertMode::BgraToAyuv),
            ("c444_10", WinCodecKind::Hevc10Bit444, WinColorSpace::Hdr10PqBt2020, HdrConvertMode::ScrgbToY410),
        ] {
            let (_, bf) = HdrShaderPipeline::choose_path_and_bind_flags(&dev, cm).expect("bf");
            let r144 = probe_onevpl_4k_tier(&dev, &ctx, c, col, cm.dst_format(), bf, 144);
            let r60 = probe_onevpl_4k_tier(&dev, &ctx, c, col, cm.dst_format(), bf, 60);
            println!("ONEVPL_4K_DIAG {tag} @144={r144:?} @60={r60:?}");
        }

        let main10_fps = probe_onevpl_encoder(WinCodecKind::Hevc10BitMain10, WinColorSpace::Hdr10PqBt2020);
        let c444_8_fps = probe_onevpl_encoder(WinCodecKind::Hevc8Bit444, WinColorSpace::SdrBt709);
        let c444_10_fps = probe_onevpl_encoder(WinCodecKind::Hevc10Bit444, WinColorSpace::Hdr10PqBt2020);
        println!(
            "ONEVPL_PROBES main10_hdr={main10_fps:?} hevc8_444={c444_8_fps:?} hevc10_444_hdr={c444_10_fps:?}"
        );

        let dump_dir = std::env::var("NNREMOTE_DUMP_ONEVPL_DIR").ok();
        let hdr_pipe = HdrShaderPipeline::new(&dev).expect("HdrShaderPipeline");

        // 生成 4K RGBA16F 合成 HDR 测试源（黑/1000-nit 白/纯红/纯蓝）和 4K BGRA8 合成 1px 细线测试源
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
        let mut src_fp16 = None;
        unsafe {
            let d = D3D11_TEXTURE2D_DESC {
                Width: 3840,
                Height: 2160,
                MipLevels: 1,
                ArraySize: 1,
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let s = windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA {
                pSysMem: fp16.as_ptr().cast(),
                SysMemPitch: 3840 * 8,
                SysMemSlicePitch: 0,
            };
            dev.CreateTexture2D(&d, Some(&s), Some(&mut src_fp16))
                .expect("fp16 tex");
        }
        let src_fp16 = src_fp16.unwrap();

        let mut bgra = vec![0u8; 3840 * 2160 * 4];
        for y in 0..2160usize {
            let row = y * 3840 * 4;
            for x in 0..3840usize {
                let p = row + x * 4;
                // 1px 交替纯红/纯青细线，检验 4:4:4 零色度扩散
                let red = (x % 2) == 0;
                bgra[p] = if red { 0 } else { 255 };
                bgra[p + 1] = if red { 0 } else { 255 };
                bgra[p + 2] = if red { 255 } else { 0 };
                bgra[p + 3] = 255;
            }
        }
        let mut src_bgra = None;
        unsafe {
            let d = D3D11_TEXTURE2D_DESC {
                Width: 3840,
                Height: 2160,
                MipLevels: 1,
                ArraySize: 1,
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let s = windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA {
                pSysMem: bgra.as_ptr().cast(),
                SysMemPitch: 3840 * 4,
                SysMemSlicePitch: 0,
            };
            dev.CreateTexture2D(&d, Some(&s), Some(&mut src_bgra))
                .expect("bgra tex");
        }
        let src_bgra = src_bgra.unwrap();

        let cases = [
            (
                "main10_hdr",
                WinCodecKind::Hevc10BitMain10,
                WinColorSpace::Hdr10PqBt2020,
                HdrConvertMode::ScrgbToP010,
                main10_fps,
                &src_fp16,
            ),
            (
                "hevc8_444",
                WinCodecKind::Hevc8Bit444,
                WinColorSpace::SdrBt709,
                HdrConvertMode::BgraToAyuv,
                c444_8_fps,
                &src_bgra,
            ),
            (
                "hevc10_444_hdr",
                WinCodecKind::Hevc10Bit444,
                WinColorSpace::Hdr10PqBt2020,
                HdrConvertMode::ScrgbToY410,
                c444_10_fps,
                &src_fp16,
            ),
        ];

        for (tag, codec, color, cmode, probed_fps, src_tex) in cases {
            let Some(fps) = probed_fps else {
                println!("CASE {tag}: SKIPPED (probe returned None)");
                continue;
            };
            let (path_mode, bind_flags) =
                HdrShaderPipeline::choose_path_and_bind_flags(&dev, cmode).expect("bind");
            let dst_desc = D3D11_TEXTURE2D_DESC {
                Width: 3840,
                Height: 2160,
                MipLevels: 1,
                ArraySize: 1,
                Format: cmode.dst_format(),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: bind_flags,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let surf = Surface::allocate(&dev, &dst_desc).expect("Surface");
            let views = HdrShaderPipeline::create_output_views(&dev, &surf.texture, cmode, path_mode)
                .expect("views");
            // 热身 1 次后测 20 帧均值 GPU 转换耗时
            hdr_pipe
                .convert(&dev, &ctx, src_tex, 3840, 2160, 3840, 2160, 203.0, cmode, &views)
                .expect("warmup");
            surf.mark_gpu_work(&ctx);
            unsafe { ctx.Flush() };
            let _ = surf.finish();
            let t0 = Instant::now();
            for _ in 0..20 {
                hdr_pipe
                    .convert(&dev, &ctx, src_tex, 3840, 2160, 3840, 2160, 203.0, cmode, &views)
                    .expect("convert");
            }
            surf.mark_gpu_work(&ctx);
            unsafe { ctx.Flush() };
            let _ = surf.finish();
            let cs_avg_ms = (t0.elapsed().as_secs_f64() * 1000.0) / 20.0;

            let mut enc = OneVplHardwareEncoder::new(
                codec,
                color,
                3840,
                2160,
                fps,
                35_000_000,
                if fps > 60 { 180_000_000 } else { 75_000_000 },
                &dev,
            )
            .expect("OneVplHardwareEncoder");

            let mut writer = dump_dir.as_ref().map(|d| {
                let _ = std::fs::create_dir_all(d);
                std::io::BufWriter::new(
                    std::fs::File::create(format!("{d}/{tag}.bin")).expect("create"),
                )
            });
            let mut produced = 0usize;
            let mut submitted = 0usize;
            let t_enc = Instant::now();
            let target = 60usize;
            while produced < target && t_enc.elapsed() < Duration::from_secs(10) {
                for pkt in enc.poll().expect("poll") {
                    if pkt.is_idr {
                        let sps = parse_hevc_sps_from_annex_b(&pkt.annex_b);
                        println!(
                            "CASE {tag} IDR sps={sps:?} bytes={} cs_avg_ms={cs_avg_ms:.3}",
                            pkt.annex_b.len()
                        );
                    }
                    if let Some(ref mut f) = writer {
                        use std::io::Write;
                        f.write_all(&(pkt.annex_b.len() as u32).to_be_bytes()).unwrap();
                        f.write_all(&pkt.annex_b).unwrap();
                    }
                    produced += 1;
                }
                if submitted < target + 4 && enc.can_submit() {
                    let pts = ((submitted as u64) * 1_000_000) / u64::from(fps);
                    for pkt in enc.encode_surface(surf.clone(), pts).expect("encode") {
                        if pkt.is_idr {
                            let sps = parse_hevc_sps_from_annex_b(&pkt.annex_b);
                            println!(
                                "CASE {tag} IDR sps={sps:?} bytes={} cs_avg_ms={cs_avg_ms:.3}",
                                pkt.annex_b.len()
                            );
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
                    std::thread::yield_now();
                }
            }
            let enc_fps = (produced as f64) / t_enc.elapsed().as_secs_f64().max(0.001);
            // 验证动态热调码率（Reset + BRCParamMultiplier=16 -> 200 Mbps）
            let br_ok = enc.set_bitrate(200_000_000);
            println!(
                "CASE {tag} DONE fps_tier={fps} produced={produced}/{target} enc_fps={enc_fps:.1} set_bitrate_200m={br_ok}"
            );
            assert!(produced >= target);
        }
        assert!(main10_fps.is_some(), "Intel Arc 应通过 oneVPL Main10 HDR 探测");
    }
}
