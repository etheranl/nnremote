//! Offline-compiled D3D11 HLSL HDR/4:4:4 color-conversion pipeline (`cs_5_0` Typed UAV primary +
//! controlled 2-pass `ps_5_0` RTV fallback for GPUs that disallow `P010`/`NV12` Typed UAV).
//!
//! Zero runtime `d3dcompiler_47.dll` dependency: all DXBC blobs are compiled offline from
//! `shaders/hdr_convert.hlsl` and embedded in `hdr_shader_dxbc.rs`.

use crate::hdr_shader_dxbc as dxbc;
use windows::Win32::Graphics::Direct3D::{
    D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_SRV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11ComputeShader, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RenderTargetView, ID3D11Texture2D, ID3D11UnorderedAccessView, ID3D11VertexShader,
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BIND_UNORDERED_ACCESS, D3D11_BUFFER_DESC, D3D11_CPU_ACCESS_READ,
    D3D11_CPU_ACCESS_WRITE, D3D11_FORMAT_SUPPORT_RENDER_TARGET,
    D3D11_FORMAT_SUPPORT_TYPED_UNORDERED_ACCESS_VIEW, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_MAP_WRITE_DISCARD, D3D11_RENDER_TARGET_VIEW_DESC, D3D11_RENDER_TARGET_VIEW_DESC_0,
    D3D11_RTV_DIMENSION_TEXTURE2D, D3D11_SHADER_RESOURCE_VIEW_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_SUBRESOURCE_DATA, D3D11_TEX2D_RTV, D3D11_TEX2D_SRV,
    D3D11_TEX2D_UAV, D3D11_TEXTURE2D_DESC, D3D11_UAV_DIMENSION_TEXTURE2D,
    D3D11_UNORDERED_ACCESS_VIEW_DESC, D3D11_UNORDERED_ACCESS_VIEW_DESC_0, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_DYNAMIC, D3D11_USAGE_STAGING, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_AYUV, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_P010,
    DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16_UNORM,
    DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM,
    DXGI_FORMAT_Y410, DXGI_SAMPLE_DESC,
};

#[repr(C)]
#[derive(Clone, Copy)]
struct HdrParamsCBuffer {
    src_width: u32,
    src_height: u32,
    dst_width: u32,
    dst_height: u32,
    sdr_white_nits: f32,
    flags: u32,
    _pad: [f32; 2],
}

/// 目标输出纹理所需的 D3D11 绑定模式（优先 `ComputeUav`，对不支持平面 UAV 的显卡受控退化到 `PixelRtv`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertPathMode {
    ComputeUav,
    PixelRtv,
}

/// 支持的所有 GPU 色彩空间转换类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdrConvertMode {
    ScrgbToP010,
    ScrgbToY410,
    ScrgbToAbgr10PqRgb { swap_rb: bool },
    ScrgbToSdrNv12,
    ScrgbToSdrAyuv,
    BgraToAyuv,
}

impl HdrConvertMode {
    pub fn dst_format(self) -> DXGI_FORMAT {
        match self {
            Self::ScrgbToP010 => DXGI_FORMAT_P010,
            Self::ScrgbToY410 => DXGI_FORMAT_Y410,
            Self::ScrgbToAbgr10PqRgb { .. } => DXGI_FORMAT_R10G10B10A2_UNORM,
            Self::ScrgbToSdrNv12 => DXGI_FORMAT_NV12,
            Self::ScrgbToSdrAyuv | Self::BgraToAyuv => DXGI_FORMAT_AYUV,
        }
    }

    pub fn is_planar_420(self) -> bool {
        matches!(self, Self::ScrgbToP010 | Self::ScrgbToSdrNv12)
    }
}

/// 绑定在具体 `ID3D11Device` 上的离线着色器管线实例（零运行时编译）。
pub(crate) struct HdrShaderPipeline {
    cbuffer: ID3D11Buffer,
    cs_p010: ID3D11ComputeShader,
    cs_y410: ID3D11ComputeShader,
    cs_abgr10: ID3D11ComputeShader,
    cs_sdr_nv12: ID3D11ComputeShader,
    cs_sdr_ayuv: ID3D11ComputeShader,
    cs_bgra_ayuv: ID3D11ComputeShader,
    vs_fullscreen: ID3D11VertexShader,
    ps_p010_y: ID3D11PixelShader,
    ps_p010_uv: ID3D11PixelShader,
    ps_sdr_nv12_y: ID3D11PixelShader,
    ps_sdr_nv12_uv: ID3D11PixelShader,
}

/// 为每个环形输出槽预建的视图（UAV 或双 Pass RTV），消除逐帧视图创建开销。
pub(crate) enum OutputSlotViews {
    PlanarUav {
        y_uav: ID3D11UnorderedAccessView,
        uv_uav: ID3D11UnorderedAccessView,
    },
    PlanarRtv {
        y_rtv: ID3D11RenderTargetView,
        uv_rtv: ID3D11RenderTargetView,
    },
    PackedUav {
        uav: ID3D11UnorderedAccessView,
    },
}

impl HdrShaderPipeline {
    pub(crate) fn new(dev: &ID3D11Device) -> Result<Self, String> {
        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<HdrParamsCBuffer>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut cbuffer = None;
        unsafe { dev.CreateBuffer(&cb_desc, None, Some(&mut cbuffer)) }
            .map_err(|e| format!("创建 HDR 常量缓冲失败: {e}"))?;
        let cbuffer = cbuffer.ok_or("HDR 常量缓冲为空")?;

        let make_cs = |blob: &[u8], name: &str| -> Result<ID3D11ComputeShader, String> {
            let mut cs = None;
            unsafe { dev.CreateComputeShader(blob, None, Some(&mut cs)) }
                .map_err(|e| format!("加载离线 ComputeShader({name}) 失败: {e}"))?;
            cs.ok_or_else(|| format!("ComputeShader({name}) 为空"))
        };
        let make_ps = |blob: &[u8], name: &str| -> Result<ID3D11PixelShader, String> {
            let mut ps = None;
            unsafe { dev.CreatePixelShader(blob, None, Some(&mut ps)) }
                .map_err(|e| format!("加载离线 PixelShader({name}) 失败: {e}"))?;
            ps.ok_or_else(|| format!("PixelShader({name}) 为空"))
        };
        let mut vs = None;
        unsafe { dev.CreateVertexShader(dxbc::FULLSCREEN_VS, None, Some(&mut vs)) }
            .map_err(|e| format!("加载离线 VertexShader 失败: {e}"))?;
        let vs_fullscreen = vs.ok_or("VertexShader 为空")?;

        Ok(Self {
            cbuffer,
            cs_p010: make_cs(dxbc::SCRGB_TO_P010_CS, "scrgb_to_p010")?,
            cs_y410: make_cs(dxbc::SCRGB_TO_Y410_CS, "scrgb_to_y410")?,
            cs_abgr10: make_cs(dxbc::SCRGB_TO_ABGR10_PQ_RGB_CS, "scrgb_to_abgr10")?,
            cs_sdr_nv12: make_cs(dxbc::SCRGB_TO_SDR_NV12_CS, "scrgb_to_sdr_nv12")?,
            cs_sdr_ayuv: make_cs(dxbc::SCRGB_TO_SDR_AYUV_CS, "scrgb_to_sdr_ayuv")?,
            cs_bgra_ayuv: make_cs(dxbc::BGRA_TO_AYUV_CS, "bgra_to_ayuv")?,
            vs_fullscreen,
            ps_p010_y: make_ps(dxbc::SCRGB_TO_P010_Y_PS, "scrgb_to_p010_y")?,
            ps_p010_uv: make_ps(dxbc::SCRGB_TO_P010_UV_PS, "scrgb_to_p010_uv")?,
            ps_sdr_nv12_y: make_ps(dxbc::SCRGB_TO_SDR_NV12_Y_PS, "scrgb_to_sdr_nv12_y")?,
            ps_sdr_nv12_uv: make_ps(dxbc::SCRGB_TO_SDR_NV12_UV_PS, "scrgb_to_sdr_nv12_uv")?,
        })
    }

    /// 检测目标输出格式的最佳绑定标志与转换路径（`ComputeUav` 优先，平面格式在无 UAV 时自动回落 `PixelRtv`）。
    pub(crate) fn choose_path_and_bind_flags(
        dev: &ID3D11Device,
        mode: HdrConvertMode,
    ) -> Result<(ConvertPathMode, u32), String> {
        let fmt = mode.dst_format();
        let support = unsafe { dev.CheckFormatSupport(fmt).unwrap_or(0) };
        let can_uav = (support & (D3D11_FORMAT_SUPPORT_TYPED_UNORDERED_ACCESS_VIEW.0 as u32)) != 0;
        let can_rtv = (support & (D3D11_FORMAT_SUPPORT_RENDER_TARGET.0 as u32)) != 0;

        // 即使 CheckFormatSupport 报告支持，某些驱动对 YUV 平面纹理仍可能拒绝 UAV；用最小 16×16 试建实测
        if can_uav || !mode.is_planar_420() {
            let bind_uav = (D3D11_BIND_UNORDERED_ACCESS.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32
                | if can_rtv {
                    D3D11_BIND_RENDER_TARGET.0 as u32
                } else {
                    0
                };
            if try_create_views_on_trial_texture(dev, mode, ConvertPathMode::ComputeUav, bind_uav)
                .is_ok()
            {
                return Ok((ConvertPathMode::ComputeUav, bind_uav));
            }
            // 再尝试不带 RENDER_TARGET 的纯 UAV + SRV（Y410 无 RenderTarget 支持）
            let bind_uav_only =
                (D3D11_BIND_UNORDERED_ACCESS.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
            if bind_uav_only != bind_uav
                && try_create_views_on_trial_texture(
                    dev,
                    mode,
                    ConvertPathMode::ComputeUav,
                    bind_uav_only,
                )
                .is_ok()
            {
                return Ok((ConvertPathMode::ComputeUav, bind_uav_only));
            }
        }

        if mode.is_planar_420() {
            let bind_rtv = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
            if try_create_views_on_trial_texture(dev, mode, ConvertPathMode::PixelRtv, bind_rtv)
                .is_ok()
            {
                return Ok((ConvertPathMode::PixelRtv, bind_rtv));
            }
            let bind_rtv_only = D3D11_BIND_RENDER_TARGET.0 as u32;
            if try_create_views_on_trial_texture(
                dev,
                mode,
                ConvertPathMode::PixelRtv,
                bind_rtv_only,
            )
            .is_ok()
            {
                return Ok((ConvertPathMode::PixelRtv, bind_rtv_only));
            }
        }

        Err(format!("GPU 不支持 {:?} 的 UAV 或 RTV 色彩转换视图", mode))
    }

    pub(crate) fn create_output_views(
        dev: &ID3D11Device,
        tex: &ID3D11Texture2D,
        mode: HdrConvertMode,
        path: ConvertPathMode,
    ) -> Result<OutputSlotViews, String> {
        create_slot_views(dev, tex, mode, path)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn convert(
        &self,
        dev: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        sdr_white_nits: f32,
        mode: HdrConvertMode,
        views: &OutputSlotViews,
    ) -> Result<(), String> {
        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src.GetDesc(&mut src_desc) };
        let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: src_desc.Format,
            ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };
        let mut srv = None;
        unsafe { dev.CreateShaderResourceView(src, Some(&srv_desc), Some(&mut srv)) }
            .map_err(|e| format!("创建源纹理 SRV 失败: {e}"))?;
        let srv = srv.ok_or("源纹理 SRV 为空")?;

        let flags = match mode {
            HdrConvertMode::ScrgbToAbgr10PqRgb { swap_rb: true } => 1u32,
            _ => 0u32,
        };
        let params = HdrParamsCBuffer {
            src_width: src_w.max(1),
            src_height: src_h.max(1),
            dst_width: dst_w.max(1),
            dst_height: dst_h.max(1),
            sdr_white_nits: sdr_white_nits.clamp(80.0, 1000.0),
            flags,
            _pad: [0.0, 0.0],
        };
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&self.cbuffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .map_err(|e| format!("映射 HDR 常量缓冲失败: {e}"))?;
            std::ptr::copy_nonoverlapping(
                &params as *const HdrParamsCBuffer,
                mapped.pData as *mut HdrParamsCBuffer,
                1,
            );
            ctx.Unmap(&self.cbuffer, 0);
        }

        match views {
            OutputSlotViews::PlanarUav { y_uav, uv_uav } => {
                let cs = match mode {
                    HdrConvertMode::ScrgbToP010 => &self.cs_p010,
                    HdrConvertMode::ScrgbToSdrNv12 => &self.cs_sdr_nv12,
                    _ => return Err("转换模式与 PlanarUav 视图不匹配".into()),
                };
                let gx = dst_w.div_ceil(16);
                let gy = dst_h.div_ceil(16);
                unsafe {
                    let uavs = [Some(y_uav.clone()), Some(uv_uav.clone())];
                    let null_uavs: [Option<ID3D11UnorderedAccessView>; 2] = [None, None];
                    ctx.CSSetShader(cs, None);
                    ctx.CSSetConstantBuffers(0, Some(&[Some(self.cbuffer.clone())]));
                    ctx.CSSetShaderResources(0, Some(&[Some(srv)]));
                    ctx.CSSetUnorderedAccessViews(0, 2, Some(uavs.as_ptr()), None);
                    ctx.Dispatch(gx, gy, 1);
                    // 立即解绑 SRV/UAV，防止编码器或下一帧复用纹理触发 D3D11 资源争用
                    ctx.CSSetUnorderedAccessViews(0, 2, Some(null_uavs.as_ptr()), None);
                    ctx.CSSetShaderResources(0, Some(&[None]));
                    ctx.CSSetShader(None, None);
                }
            }
            OutputSlotViews::PackedUav { uav } => {
                let cs = match mode {
                    HdrConvertMode::ScrgbToY410 => &self.cs_y410,
                    HdrConvertMode::ScrgbToAbgr10PqRgb { .. } => &self.cs_abgr10,
                    HdrConvertMode::ScrgbToSdrAyuv => &self.cs_sdr_ayuv,
                    HdrConvertMode::BgraToAyuv => &self.cs_bgra_ayuv,
                    _ => return Err("转换模式与 PackedUav 视图不匹配".into()),
                };
                let gx = dst_w.div_ceil(8);
                let gy = dst_h.div_ceil(8);
                unsafe {
                    let uavs = [Some(uav.clone())];
                    let null_uavs: [Option<ID3D11UnorderedAccessView>; 1] = [None];
                    ctx.CSSetShader(cs, None);
                    ctx.CSSetConstantBuffers(0, Some(&[Some(self.cbuffer.clone())]));
                    ctx.CSSetShaderResources(0, Some(&[Some(srv)]));
                    ctx.CSSetUnorderedAccessViews(0, 1, Some(uavs.as_ptr()), None);
                    ctx.Dispatch(gx, gy, 1);
                    ctx.CSSetUnorderedAccessViews(0, 1, Some(null_uavs.as_ptr()), None);
                    ctx.CSSetShaderResources(0, Some(&[None]));
                    ctx.CSSetShader(None, None);
                }
            }
            OutputSlotViews::PlanarRtv { y_rtv, uv_rtv } => {
                let (ps_y, ps_uv) = match mode {
                    HdrConvertMode::ScrgbToP010 => (&self.ps_p010_y, &self.ps_p010_uv),
                    HdrConvertMode::ScrgbToSdrNv12 => (&self.ps_sdr_nv12_y, &self.ps_sdr_nv12_uv),
                    _ => return Err("转换模式与 PlanarRtv 视图不匹配".into()),
                };
                let vp_y = D3D11_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: dst_w as f32,
                    Height: dst_h as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                };
                let vp_uv = D3D11_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: (dst_w / 2).max(1) as f32,
                    Height: (dst_h / 2).max(1) as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                };
                unsafe {
                    ctx.IASetInputLayout(None);
                    ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                    ctx.VSSetShader(&self.vs_fullscreen, None);
                    ctx.PSSetConstantBuffers(0, Some(&[Some(self.cbuffer.clone())]));
                    ctx.PSSetShaderResources(0, Some(&[Some(srv)]));

                    // Pass 1: Y plane (W x H)
                    ctx.RSSetViewports(Some(&[vp_y]));
                    ctx.OMSetRenderTargets(Some(&[Some(y_rtv.clone())]), None);
                    ctx.PSSetShader(ps_y, None);
                    ctx.Draw(3, 0);

                    // Pass 2: UV plane (W/2 x H/2)
                    ctx.RSSetViewports(Some(&[vp_uv]));
                    ctx.OMSetRenderTargets(Some(&[Some(uv_rtv.clone())]), None);
                    ctx.PSSetShader(ps_uv, None);
                    ctx.Draw(3, 0);

                    // 立即解绑 RTV/SRV
                    ctx.OMSetRenderTargets(Some(&[None]), None);
                    ctx.PSSetShaderResources(0, Some(&[None]));
                    ctx.PSSetShader(None, None);
                    ctx.VSSetShader(None, None);
                }
            }
        }
        Ok(())
    }
}

fn try_create_views_on_trial_texture(
    dev: &ID3D11Device,
    mode: HdrConvertMode,
    path: ConvertPathMode,
    bind_flags: u32,
) -> Result<(), String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 16,
        Height: 16,
        MipLevels: 1,
        ArraySize: 1,
        Format: mode.dst_format(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind_flags,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe { dev.CreateTexture2D(&desc, None, Some(&mut tex)) }
        .map_err(|e| format!("试建目标纹理失败: {e}"))?;
    let tex = tex.ok_or("试建目标纹理为空")?;
    let _views = create_slot_views(dev, &tex, mode, path)?;
    Ok(())
}

fn create_slot_views(
    dev: &ID3D11Device,
    tex: &ID3D11Texture2D,
    mode: HdrConvertMode,
    path: ConvertPathMode,
) -> Result<OutputSlotViews, String> {
    match (mode, path) {
        (HdrConvertMode::ScrgbToP010, ConvertPathMode::ComputeUav) => {
            let y_uav = create_uav(dev, tex, DXGI_FORMAT_R16_UNORM)?;
            let uv_uav = create_uav(dev, tex, DXGI_FORMAT_R16G16_UNORM)?;
            Ok(OutputSlotViews::PlanarUav { y_uav, uv_uav })
        }
        (HdrConvertMode::ScrgbToP010, ConvertPathMode::PixelRtv) => {
            let y_rtv = create_rtv(dev, tex, DXGI_FORMAT_R16_UNORM)?;
            let uv_rtv = create_rtv(dev, tex, DXGI_FORMAT_R16G16_UNORM)?;
            Ok(OutputSlotViews::PlanarRtv { y_rtv, uv_rtv })
        }
        (HdrConvertMode::ScrgbToSdrNv12, ConvertPathMode::ComputeUav) => {
            let y_uav = create_uav(dev, tex, DXGI_FORMAT_R8_UNORM)?;
            let uv_uav = create_uav(dev, tex, DXGI_FORMAT_R8G8_UNORM)?;
            Ok(OutputSlotViews::PlanarUav { y_uav, uv_uav })
        }
        (HdrConvertMode::ScrgbToSdrNv12, ConvertPathMode::PixelRtv) => {
            let y_rtv = create_rtv(dev, tex, DXGI_FORMAT_R8_UNORM)?;
            let uv_rtv = create_rtv(dev, tex, DXGI_FORMAT_R8G8_UNORM)?;
            Ok(OutputSlotViews::PlanarRtv { y_rtv, uv_rtv })
        }
        (HdrConvertMode::ScrgbToY410, ConvertPathMode::ComputeUav)
        | (HdrConvertMode::ScrgbToAbgr10PqRgb { .. }, ConvertPathMode::ComputeUav) => {
            let uav = create_uav(dev, tex, DXGI_FORMAT_R10G10B10A2_UNORM)?;
            Ok(OutputSlotViews::PackedUav { uav })
        }
        (HdrConvertMode::ScrgbToSdrAyuv, ConvertPathMode::ComputeUav)
        | (HdrConvertMode::BgraToAyuv, ConvertPathMode::ComputeUav) => {
            let uav = create_uav(dev, tex, DXGI_FORMAT_R8G8B8A8_UNORM)?;
            Ok(OutputSlotViews::PackedUav { uav })
        }
        _ => Err(format!("不支持的视图组合: {mode:?} / {path:?}")),
    }
}

fn create_uav(
    dev: &ID3D11Device,
    tex: &ID3D11Texture2D,
    format: DXGI_FORMAT,
) -> Result<ID3D11UnorderedAccessView, String> {
    let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D11_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_UAV { MipSlice: 0 },
        },
    };
    let mut uav = None;
    unsafe { dev.CreateUnorderedAccessView(tex, Some(&desc), Some(&mut uav)) }
        .map_err(|e| format!("CreateUnorderedAccessView({format:?}) 失败: {e}"))?;
    uav.ok_or_else(|| format!("UAV({format:?}) 为空"))
}

fn create_rtv(
    dev: &ID3D11Device,
    tex: &ID3D11Texture2D,
    format: DXGI_FORMAT,
) -> Result<ID3D11RenderTargetView, String> {
    let desc = D3D11_RENDER_TARGET_VIEW_DESC {
        Format: format,
        ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_RTV { MipSlice: 0 },
        },
    };
    let mut rtv = None;
    unsafe { dev.CreateRenderTargetView(tex, Some(&desc), Some(&mut rtv)) }
        .map_err(|e| format!("CreateRenderTargetView({format:?}) 失败: {e}"))?;
    rtv.ok_or_else(|| format!("RTV({format:?}) 为空"))
}

/// 将 IEEE-754 f32 转为 IEEE-754 binary16 (f16) 位表示（用于合成测试色块构造 RGBA16F）。
fn f32_to_f16_bits(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;
    if exp == 0 {
        return sign;
    }
    if exp == 255 {
        return sign | 0x7C00 | if mant != 0 { 1 } else { 0 };
    }
    let new_exp = exp - 127 + 15;
    if new_exp >= 31 {
        return sign | 0x7C00;
    }
    if new_exp <= 0 {
        return sign;
    }
    sign | ((new_exp as u16) << 10) | ((mant >> 13) as u16)
}

/// 构造 16×16 合成 scRGB RGBA16F 四象限校验纹理：
/// - 左上 (0..8, 0..8): 绝对黑 (0, 0, 0)
/// - 右上 (8..16, 0..8): 1000-nit 中性白 (12.5, 12.5, 12.5)
/// - 左下 (0..8, 8..16): 1000-nit 纯红 (12.5, 0, 0)
/// - 右下 (8..16, 8..16): 1000-nit 纯蓝 (0, 0, 12.5)
fn create_synthetic_scrgb_patch(dev: &ID3D11Device) -> Result<ID3D11Texture2D, String> {
    let w = 16usize;
    let h = 16usize;
    let mut data = vec![0u16; w * h * 4];
    let one = f32_to_f16_bits(1.0);
    let nit1000 = f32_to_f16_bits(12.5); // 12.5 * 80 nits = 1000 nits
    for y in 0..h {
        for x in 0..w {
            let (r, g, b) = match (x >= 8, y >= 8) {
                (false, false) => (0u16, 0u16, 0u16),
                (true, false) => (nit1000, nit1000, nit1000),
                (false, true) => (nit1000, 0u16, 0u16),
                (true, true) => (0u16, 0u16, nit1000),
            };
            let idx = (y * w + x) * 4;
            data[idx] = r;
            data[idx + 1] = g;
            data[idx + 2] = b;
            data[idx + 3] = one;
        }
    }
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w as u32,
        Height: h as u32,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let sub = D3D11_SUBRESOURCE_DATA {
        pSysMem: data.as_ptr().cast(),
        SysMemPitch: (w * 8) as u32,
        SysMemSlicePitch: 0,
    };
    let mut tex = None;
    unsafe { dev.CreateTexture2D(&desc, Some(&sub), Some(&mut tex)) }
        .map_err(|e| format!("创建合成 scRGB 测试纹理失败: {e}"))?;
    tex.ok_or_else(|| "合成 scRGB 测试纹理为空".into())
}

/// 启动自检（失败关闭）：实际运行 `hdr_shader` 转换 1 帧 16×16 合成色块并 GPU 回读验证码值合规性。
pub fn verify_gpu_conversion_readback(
    dev: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    mode: HdrConvertMode,
) -> Result<ConvertPathMode, String> {
    let pipe = HdrShaderPipeline::new(dev)?;
    let (path, bind_flags) = HdrShaderPipeline::choose_path_and_bind_flags(dev, mode)?;
    let src = if mode == HdrConvertMode::BgraToAyuv {
        let mut bgra = vec![0u8; 16 * 16 * 4];
        for y in 0..16usize {
            for x in 0..16usize {
                let (b, g, r) = if x >= 8 { (255, 255, 255) } else { (0, 0, 0) };
                let idx = (y * 16 + x) * 4;
                bgra[idx] = b;
                bgra[idx + 1] = g;
                bgra[idx + 2] = r;
                bgra[idx + 3] = 255;
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 16,
            Height: 16,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let sub = D3D11_SUBRESOURCE_DATA {
            pSysMem: bgra.as_ptr().cast(),
            SysMemPitch: 16 * 4,
            SysMemSlicePitch: 0,
        };
        let mut t = None;
        unsafe { dev.CreateTexture2D(&desc, Some(&sub), Some(&mut t)) }
            .map_err(|e| format!("创建合成 BGRA 测试纹理失败: {e}"))?;
        t.ok_or("合成 BGRA 测试纹理为空")?
    } else {
        create_synthetic_scrgb_patch(dev)?
    };

    let dst_desc = D3D11_TEXTURE2D_DESC {
        Width: 16,
        Height: 16,
        MipLevels: 1,
        ArraySize: 1,
        Format: mode.dst_format(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind_flags,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut dst = None;
    unsafe { dev.CreateTexture2D(&dst_desc, None, Some(&mut dst)) }
        .map_err(|e| format!("创建自检目标纹理失败: {e}"))?;
    let dst = dst.ok_or("自检目标纹理为空")?;
    let views = HdrShaderPipeline::create_output_views(dev, &dst, mode, path)?;
    pipe.convert(dev, ctx, &src, 16, 16, 16, 16, 203.0, mode, &views)?;

    let mut stage_desc = dst_desc;
    stage_desc.Usage = D3D11_USAGE_STAGING;
    stage_desc.BindFlags = 0;
    stage_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    let mut staging = None;
    unsafe { dev.CreateTexture2D(&stage_desc, None, Some(&mut staging)) }
        .map_err(|e| format!("创建自检回读纹理失败: {e}"))?;
    let staging = staging.ok_or("自检回读纹理为空")?;

    unsafe {
        ctx.CopyResource(&staging, &dst);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|e| format!("映射自检回读纹理失败: {e}"))?;
        let pitch = mapped.RowPitch as usize;
        let base = mapped.pData as *const u8;
        let check = match mode {
            HdrConvertMode::ScrgbToP010 => {
                // Y plane: 16 rows x 16 u16; UV plane: 8 rows x 16 u16 (8 Cb/Cr pairs)
                let mut ok = Ok(());
                for y in 0..16usize {
                    let row = std::slice::from_raw_parts(base.add(y * pitch) as *const u16, 16);
                    for (x, &raw) in row.iter().enumerate() {
                        if (raw & 0x3F) != 0 {
                            ok = Err(format!("P010 低 6 位非零 ({x},{y}) raw=0x{raw:04x}"));
                            break;
                        }
                        let c10 = raw >> 6;
                        if !(64..=940).contains(&c10) {
                            ok = Err(format!("P010 Y 超出视频范围 ({x},{y}) y10={c10}"));
                            break;
                        }
                        if x < 8 && y < 8 && c10 != 64 {
                            ok = Err(format!("P010 黑位偏差 ({x},{y}) y10={c10} != 64"));
                            break;
                        }
                        if x >= 8 && y < 8 && !(716..=730).contains(&c10) {
                            ok = Err(format!("P010 1000-nit 白位偏差 ({x},{y}) y10={c10}"));
                            break;
                        }
                    }
                    if ok.is_err() {
                        break;
                    }
                }
                if ok.is_ok() {
                    for y in 0..8usize {
                        let row =
                            std::slice::from_raw_parts(base.add((16 + y) * pitch) as *const u16, 16);
                        for (x, &raw) in row.iter().enumerate() {
                            if (raw & 0x3F) != 0 {
                                ok = Err(format!("P010 UV 低 6 位非零 ({x},{y}) raw=0x{raw:04x}"));
                                break;
                            }
                            let c10 = raw >> 6;
                            if !(64..=960).contains(&c10) {
                                ok = Err(format!("P010 UV 超出视频范围 ({x},{y}) c10={c10}"));
                                break;
                            }
                            if y < 4 && !(510..=514).contains(&c10) {
                                ok = Err(format!("P010 中性色度偏差 ({x},{y}) c10={c10}"));
                                break;
                            }
                        }
                        if ok.is_err() {
                            break;
                        }
                    }
                }
                ok
            }
            HdrConvertMode::ScrgbToY410 => {
                let mut ok = Ok(());
                for y in 0..16usize {
                    let row = std::slice::from_raw_parts(base.add(y * pitch) as *const u32, 16);
                    for (x, &w) in row.iter().enumerate() {
                        let u = w & 0x3FF;
                        let luma = (w >> 10) & 0x3FF;
                        let v = (w >> 20) & 0x3FF;
                        if !(64..=940).contains(&luma)
                            || !(64..=960).contains(&u)
                            || !(64..=960).contains(&v)
                        {
                            ok = Err(format!("Y410 越界 ({x},{y}) u={u} y={luma} v={v}"));
                            break;
                        }
                        if x < 8 && y < 8 && (luma != 64 || u != 512 || v != 512) {
                            ok = Err(format!("Y410 黑位偏差 ({x},{y}) u={u} y={luma} v={v}"));
                            break;
                        }
                        if x >= 8 && y < 8 && !(716..=730).contains(&luma) {
                            ok = Err(format!("Y410 1000-nit 白位偏差 ({x},{y}) y={luma}"));
                            break;
                        }
                    }
                    if ok.is_err() {
                        break;
                    }
                }
                ok
            }
            HdrConvertMode::ScrgbToAbgr10PqRgb { swap_rb } => {
                // RD-057: 前置 PQ RGB 分流绝不能带 YCbCr 矩阵或 64/512 偏置
                let mut ok = Ok(());
                for y in 0..16usize {
                    let row = std::slice::from_raw_parts(base.add(y * pitch) as *const u32, 16);
                    for (x, &w) in row.iter().enumerate() {
                        let c0 = w & 0x3FF;
                        let c1 = (w >> 10) & 0x3FF;
                        let c2 = (w >> 20) & 0x3FF;
                        let (r, g, b) = if swap_rb { (c2, c1, c0) } else { (c0, c1, c2) };
                        if x < 8 && y < 8 && (r != 0 || g != 0 || b != 0) {
                            ok = Err(format!("ABGR10 PQ RGB 黑位非零 ({x},{y}) rgb=({r},{g},{b})"));
                            break;
                        }
                        if x >= 8
                            && y < 8
                            && (!(764..=774).contains(&r)
                                || !(764..=774).contains(&g)
                                || !(764..=774).contains(&b))
                        {
                            ok = Err(format!("ABGR10 1000-nit 白位偏差 ({x},{y}) rgb=({r},{g},{b})"));
                            break;
                        }
                        if x < 8 && y >= 8 && !(r > g && r > b) {
                            ok = Err(format!("ABGR10 红色通道顺序错误 ({x},{y}) rgb=({r},{g},{b})"));
                            break;
                        }
                    }
                    if ok.is_err() {
                        break;
                    }
                }
                ok
            }
            HdrConvertMode::ScrgbToSdrNv12 => {
                let mut ok = Ok(());
                for y in 0..16usize {
                    let row = std::slice::from_raw_parts(base.add(y * pitch), 16);
                    for (x, &yv) in row.iter().enumerate() {
                        if !(16..=235).contains(&yv) {
                            ok = Err(format!("SDR NV12 Y 超出范围 ({x},{y}) y={yv}"));
                            break;
                        }
                        if x < 8 && y < 8 && yv != 16 {
                            ok = Err(format!("SDR NV12 黑位偏差 ({x},{y}) y={yv}"));
                            break;
                        }
                    }
                    if ok.is_err() {
                        break;
                    }
                }
                ok
            }
            HdrConvertMode::ScrgbToSdrAyuv | HdrConvertMode::BgraToAyuv => {
                let mut ok = Ok(());
                for y in 0..16usize {
                    let row = std::slice::from_raw_parts(base.add(y * pitch), 16 * 4);
                    for x in 0..16usize {
                        let v = row[x * 4];
                        let u = row[x * 4 + 1];
                        let luma = row[x * 4 + 2];
                        if !(16..=235).contains(&luma)
                            || !(16..=240).contains(&u)
                            || !(16..=240).contains(&v)
                        {
                            ok = Err(format!("AYUV 越界 ({x},{y}) y={luma} u={u} v={v}"));
                            break;
                        }
                        if x < 8 && y < 8 && (luma != 16 || u != 128 || v != 128) {
                            ok = Err(format!("AYUV 黑位偏差 ({x},{y}) y={luma} u={u} v={v}"));
                            break;
                        }
                    }
                    if ok.is_err() {
                        break;
                    }
                }
                ok
            }
        };
        ctx.Unmap(&staging, 0);
        check?;
    }
    Ok(path)
}
