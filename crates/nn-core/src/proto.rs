use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::{NnError, Result};
use crate::identity::PermissionMask;
use crate::media::{NegotiatedVideoProfile, VideoCodec, VideoColorSpace};
use crate::window::{CursorShapeUpdate, ShareScope, WindowGeometryAck, WindowNode};

/// 主协议 ALPN（标识不兼容的主版本）。
pub const ALPN: &[u8] = b"nnremote/1";
pub const PROTOCOL_MAJOR: u16 = 1;
pub const PROTOCOL_MINOR: u16 = 3;

/// 硬性单帧上限：在分配缓冲前先行校验，杜绝恶意超大长度前缀引发 OOM。
pub const MAX_CONTROL_FRAME_BYTES: usize = 1024 * 1024; // 1 MiB
pub const MAX_VIDEO_FRAME_BYTES: usize = 8 * 1024 * 1024; // 8 MiB

/// RFC 9266 TLS 1.3 Channel Binding Exporter 标签。
pub const TLS_EXPORTER_LABEL: &[u8] = b"EXPORTER-Channel-Binding";

/// 每条 QUIC 流的 1 字节类型前缀，保证跨流解复用显式无歧义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StreamKind {
    Control = 0x01,
    Input = 0x02,
    VideoSegment = 0x03,
    PopupOverlay = 0x04,
    Audio = 0x05,
    Bulk = 0x06,
    BandwidthProbe = 0x07,
}

impl StreamKind {
    pub fn from_byte(b: u8) -> Result<Self> {
        match b {
            0x01 => Ok(Self::Control),
            0x02 => Ok(Self::Input),
            0x03 => Ok(Self::VideoSegment),
            0x04 => Ok(Self::PopupOverlay),
            0x05 => Ok(Self::Audio),
            0x06 => Ok(Self::Bulk),
            0x07 => Ok(Self::BandwidthProbe),
            other => Err(NnError::Protocol(format!("未知流类型字节: 0x{other:02x}"))),
        }
    }
}

/// 认证模式：一次性带外配对票据 或 已持久化授权重连。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AuthMode {
    PairingTicket {
        ticket_id: [u8; 16],
        channel_binding_proof: [u8; 32],
    },
    PersistedTrust {
        channel_binding_proof: [u8; 32],
    },
}

/// 编解码能力声明（能力位仅表示“硬件可用”，不代表默认启用；PROTOCOL_MINOR >= 2 新增字段均带 #[serde(default)]）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodecCapabilities {
    pub h264_8bit: bool,
    pub hevc_8bit_main: bool,
    pub hevc_10bit_main10: bool,
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
    /// HEVC RExt 8-bit 4:4:4 硬件能力
    #[serde(default)]
    pub hevc_8bit_444: bool,
    /// HEVC RExt 10-bit 4:4:4 硬件能力
    #[serde(default)]
    pub hevc_10bit_444: bool,
    /// BT.2020 ST.2084 PQ HDR10 端到端链路能力
    #[serde(default)]
    pub hdr10_pq: bool,
    /// 0 表示按老端默认 80 Mbps 处理；新版声明 500
    #[serde(default)]
    pub max_bitrate_mbps: u32,
    /// 4:4:4 分档安全帧率上限（0 表示已按全局 max_width × max_height @ max_fps 验证通过）
    #[serde(default)]
    pub max_fps_444: u32,
    /// HDR10 分档安全帧率上限（0 表示已按全局 max_width × max_height @ max_fps 验证通过）
    #[serde(default)]
    pub max_fps_hdr10: u32,
}

impl Default for CodecCapabilities {
    fn default() -> Self {
        Self {
            h264_8bit: true,
            hevc_8bit_main: false,
            hevc_10bit_main10: false,
            max_width: 3840,
            max_height: 2160,
            max_fps: 60,
            hevc_8bit_444: false,
            hevc_10bit_444: false,
            hdr10_pq: false,
            max_bitrate_mbps: 0,
            max_fps_444: 0,
            max_fps_hdr10: 0,
        }
    }
}

impl CodecCapabilities {
    pub fn effective_max_bitrate_mbps(&self) -> u32 {
        if self.max_bitrate_mbps == 0 {
            80
        } else {
            self.max_bitrate_mbps.min(500)
        }
    }

    pub fn supports_codec(&self, codec: VideoCodec) -> bool {
        match codec {
            VideoCodec::H264_8Bit => self.h264_8bit,
            VideoCodec::Hevc8BitMain => self.hevc_8bit_main,
            VideoCodec::Hevc10BitMain10 => self.hevc_10bit_main10,
            VideoCodec::Hevc8Bit444 => self.hevc_8bit_444,
            VideoCodec::Hevc10Bit444 => self.hevc_10bit_444,
        }
    }

    /// 计算某档编码与色彩空间在本端实际通过探测的安全帧率上限（RD-036）。
    pub fn effective_tier_fps(&self, codec: VideoCodec, color_space: VideoColorSpace) -> u32 {
        let mut limit = self.max_fps;
        if codec.is_444() && self.max_fps_444 > 0 {
            limit = limit.min(self.max_fps_444);
        }
        if (color_space == VideoColorSpace::Hdr10PqBt2020 || codec.is_10bit())
            && self.max_fps_hdr10 > 0
        {
            limit = limit.min(self.max_fps_hdr10);
        }
        limit
    }
}

/// Host 显示器 DPI 缩放能力与当前倍率（Windows 支持动态实时切换 100%/125%/150%/175%/200%/...；非 Windows 平台 `supported = false`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct DisplayScaleInfo {
    pub display_index: u32,
    pub supported: bool,
    pub current_scale_pct: u32,
    pub recommended_scale_pct: u32,
    pub supported_scales_pct: Vec<u32>,
}

/// 单个显示器分辨率与刷新率档位。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

/// Host 指定显示器的分辨率能力快照（对标 Parsec / UU 远程「保持原机 / 匹配客户端 / 指定分辨率」）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct DisplayModesInfo {
    pub display_index: u32,
    pub supported: bool,
    pub current_width: u32,
    pub current_height: u32,
    pub current_refresh_hz: u32,
    pub native_width: u32,
    pub native_height: u32,
    pub modes: Vec<DisplayMode>,
}

/// 在 Host 显示器支持的档位列表中，为「自适应客户端分辨率」挑选最贴合的物理/HiDPI 分辨率。
pub fn pick_best_display_mode(
    modes: &[DisplayMode],
    target_w: u32,
    target_h: u32,
    prefer_refresh_hz: u32,
) -> Option<DisplayMode> {
    if modes.is_empty() || target_w == 0 || target_h == 0 {
        return None;
    }
    let target_aspect = (target_w as f64) / (target_h as f64);
    let target_area = (target_w as f64) * (target_h as f64);

    // 1. 优先精确命中 (width, height)，刷新率优先 >= prefer 或最高刷新率
    let exact: Vec<DisplayMode> = modes
        .iter()
        .copied()
        .filter(|m| m.width == target_w && m.height == target_h)
        .collect();
    if !exact.is_empty() {
        return exact.into_iter().max_by_key(|m| {
            let hz_ok = prefer_refresh_hz > 0 && m.refresh_hz >= prefer_refresh_hz;
            (hz_ok, m.refresh_hz)
        });
    }

    // 2. 次优匹配：先看宽高比偏差（优先同比例，避免黑边），再看面积与像素距离
    modes.iter().copied().min_by(|a, b| {
        let score = |m: &DisplayMode| -> (u8, i64, i64) {
            let aspect = (m.width as f64) / (m.height.max(1) as f64);
            let aspect_diff = ((aspect - target_aspect).abs() / target_aspect).max(0.0);
            let aspect_bucket = if aspect_diff <= 0.04 {
                0
            } else if aspect_diff <= 0.12 {
                1
            } else {
                2
            };
            let dw = (m.width as i64 - target_w as i64).abs();
            let dh = (m.height as i64 - target_h as i64).abs();
            let area_diff = (((m.width as f64) * (m.height as f64)) - target_area).abs() as i64;
            let dist = (dw + dh) * 1000 + area_diff / 4096;
            let hz_penalty = if prefer_refresh_hz > 0 && m.refresh_hz >= prefer_refresh_hz {
                0
            } else {
                -(m.refresh_hz as i64)
            };
            (aspect_bucket, dist, hz_penalty)
        };
        score(a).cmp(&score(b))
    })
}

/// Parsec / UU 远程风格会话流媒体偏好（实时可调，零重连生效；新增字段均带 #[serde(default)]）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamPreferences {
    /// 目标帧率上限：30 / 60 / 120 / 144（0 表示保持 Host 默认 60）
    pub max_fps: u32,
    /// 最大码率上限（Mbps）：0 = 自动 ABR；手动可选 20 / 50 / 100 / 200 / 500
    pub max_bitrate_mbps: u32,
    /// true = 视频流内渲染远端系统光标（兼容特殊游戏/绘图笔刷）；false = 本地 0ms 硬件光标（默认）
    pub show_remote_cursor: bool,
    /// 优先 4:4:4 真彩（默认 false 保持 4:2:0；工具栏/设置一键热切）
    #[serde(default)]
    pub prefer_444: bool,
    /// 允许 10-bit HDR10 PQ 透传（默认 false；工具栏/设置一键热切）
    #[serde(default)]
    pub prefer_hdr: bool,
}

impl Default for StreamPreferences {
    fn default() -> Self {
        Self {
            max_fps: 60,
            max_bitrate_mbps: 0,
            show_remote_cursor: false,
            prefer_444: false,
            prefer_hdr: false,
        }
    }
}

/// `StreamPreferencesAck` 增量携带的逐目标生效配置与线配置代。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedTargetProfile {
    pub window_epoch: u64,
    pub codec_config_gen: u32,
    pub profile: NegotiatedVideoProfile,
}

/// 控制流与输入流消息信封（后续可无缝替换为 Protobuf 编解码，保留完全一致的定界层）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ControlMsg {
    Hello {
        major: u16,
        minor: u16,
        client_label: String,
        max_control_bytes: u32,
        capabilities: CodecCapabilities,
    },
    HelloAck {
        major: u16,
        minor: u16,
        session_epoch: u64,
        max_control_bytes: u32,
        capabilities: CodecCapabilities,
    },
    AuthRequest {
        mode: AuthMode,
        requested_permissions: PermissionMask,
    },
    AuthResponse {
        accepted: bool,
        granted_permissions: PermissionMask,
        reason: Option<String>,
    },
    AcquireInputLease {
        session_epoch: u64,
        ttl_ms: u64,
    },
    InputLeaseAck {
        granted: bool,
        lease_id: Option<u64>,
        reason: Option<String>,
    },
    InputEvent {
        session_epoch: u64,
        window_epoch: u64,
        geometry_epoch: u64,
        input_seq: u64,
        kind: InputAction,
    },
    InputAck {
        input_seq: u64,
        accepted: bool,
        reason: Option<String>,
    },
    Ping {
        seq: u64,
        sent_at_us: u64,
    },
    Pong {
        seq: u64,
        echo_sent_at_us: u64,
    },
    /// 查询被控端当前可共享的窗口与显示器列表。
    ListWindows,
    WindowListSnapshot {
        windows: Vec<WindowNode>,
    },
    /// 订阅指定窗口或整屏视频流（协商编码格式与分辨率上限）。
    SubscribeTarget {
        scope: ShareScope,
        preferred_codec: Option<VideoCodec>,
    },
    SubscribeAck {
        accepted: bool,
        window_epoch: u64,
        geometry_epoch: u64,
        negotiated: Option<NegotiatedVideoProfile>,
        reason: Option<String>,
    },
    /// 取消订阅指定窗口/整屏视频流，及时释放 Host 侧采集与硬件编码器。
    UnsubscribeTarget {
        window_epoch: u64,
    },
    UnsubscribeAck {
        window_epoch: u64,
    },
    /// 控制端请求调整远端单窗口逻辑尺寸（Host 实际调整后以 GeometryAck 回执）。
    RequestResize {
        request_id: u64,
        window_epoch: u64,
        logical_width: u32,
        logical_height: u32,
    },
    GeometryAck(WindowGeometryAck),
    /// 查询被控端指定显示器的 DPI 缩放倍率与可选档位（默认 display_index=0 主显示器）。
    GetDisplayScale {
        display_index: u32,
    },
    DisplayScaleSnapshot(DisplayScaleInfo),
    /// 请求切换被控端指定显示器的 DPI 缩放倍率（如 100/125/150/175/200，需要 WINDOW_MANAGE 权限）。
    SetDisplayScale {
        display_index: u32,
        scale_pct: u32,
    },
    DisplayScaleAck {
        accepted: bool,
        info: DisplayScaleInfo,
        reason: Option<String>,
    },
    /// 查询被控端指定显示器可用分辨率与当前分辨率（Windows & macOS 原生支持）。
    GetDisplayModes {
        display_index: u32,
    },
    DisplayModesSnapshot(DisplayModesInfo),
    /// 切换被控端分辨率（width=0 && height=0 表示恢复被控端原始分辨率；restore_on_disconnect=true 时断开自动还原）。
    SetDisplayMode {
        display_index: u32,
        width: u32,
        height: u32,
        refresh_hz: u32,
        restore_on_disconnect: bool,
    },
    DisplayModeAck {
        accepted: bool,
        info: DisplayModesInfo,
        reason: Option<String>,
    },
    /// 实时应用帧率上限、最大码率上限、HDR/4:4:4 与光标烘焙模式（对标 Parsec / UU 远程）。
    SetStreamPreferences(StreamPreferences),
    StreamPreferencesAck {
        accepted: bool,
        applied: StreamPreferences,
        #[serde(default)]
        targets: Vec<AppliedTargetProfile>,
    },
    /// 控制端请求受控限频 IDR 关键帧（或按 VIEW 权限上报当前代连续异步硬解失败以触发排除降级）。
    RequestKeyFrame {
        window_epoch: u64,
        due_to_congestion: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failed_codec_config_gen: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failed_codec: Option<VideoCodec>,
    },
    /// Host 自主色彩变化异步推送（严格按连接门控 peer_minor >= 2 + VIEW + 活跃 window_epoch，严禁全局广播）。
    VideoColorState {
        window_epoch: u64,
        codec_config_gen: u32,
        color_space: VideoColorSpace,
        max_luminance_nits: u16,
        sdr_white_nits: u16,
    },
    /// Host 可靠下行同步光标形状/热点/显隐（主控单窗口直接设置本地 0ms OS 硬件光标）。
    CursorShape(CursorShapeUpdate),
    /// 双向剪贴板小文本内联同步（已通过隐私标记与 64 KiB 门槛校验）。
    ClipboardInline {
        mime: String,
        content_sha256: [u8; 32],
        text_utf8: String,
    },
    /// Phase 0 D3 基准命令：触发 Host 并发推送多窗口合成闭合 GOP 视频流（含可选过期分段 RESET_STREAM 演练）。
    StartVideoBench {
        window_count: u8,
        segments_per_window: u32,
        frames_per_segment: u32,
        frame_payload_bytes: u32,
        inject_stale_reset: bool,
    },
    VideoBenchAck {
        accepted: bool,
        total_segments_planned: u32,
    },
    /// Host 发送侧真实路径质量回传（peer_minor >= 3，供控制端识别“低延迟低带宽”与真实 BBR 瓶颈）。
    HostPathFeedback {
        is_relay: bool,
        bbr_bandwidth_bps: Option<u64>,
        tx_bps: u64,
        abr_target_bps: u32,
        rtt_ms: f32,
        min_rtt_ms: f32,
        loss_pct: f32,
        /// `true` 表示当前为静止桌面低负载发送（避免把空闲状态误判为窄带宽）。
        #[serde(default)]
        app_limited: bool,
    },
    /// 控制端主动发起单通道受控下行突发测速（peer_minor >= 3，低优先级 `StreamKind::BandwidthProbe`）。
    BandwidthProbeRequest {
        probe_id: u64,
        target_bytes: u32,
        duration_ms: u16,
    },
    BandwidthProbeAck {
        probe_id: u64,
        accepted: bool,
        planned_bytes: u32,
    },
    Error {
        message: String,
    },
}

/// 输入事件载荷：点击、移动、拖拽与滚轮均内联携带归一化坐标，防止跨通道乱序错点。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum InputAction {
    KeyDown { scancode: u32 },
    KeyUp { scancode: u32 },
    MouseMove { norm_x: f32, norm_y: f32 },
    MouseDown { button: u8, norm_x: f32, norm_y: f32 },
    MouseUp { button: u8, norm_x: f32, norm_y: f32 },
    MouseClick { button: u8, norm_x: f32, norm_y: f32 },
    Scroll { delta_x: f32, delta_y: f32, norm_x: f32, norm_y: f32 },
    ImeCommit { utf8: String },
}

/// 写入流类型头字节。
pub async fn write_stream_kind<W: AsyncWrite + Unpin>(writer: &mut W, kind: StreamKind) -> Result<()> {
    writer.write_all(&[kind as u8]).await?;
    Ok(())
}

/// 读取流类型头字节。
pub async fn read_stream_kind<R: AsyncRead + Unpin>(reader: &mut R) -> Result<StreamKind> {
    let mut b = [0u8; 1];
    reader.read_exact(&mut b).await?;
    StreamKind::from_byte(b[0])
}

/// 显式长度前缀定界写入（`u32 BE len + payload`），单次合并写入避免 QUIC 拆包。
pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    payload: &[u8],
    max_bytes: usize,
) -> Result<()> {
    if payload.len() > max_bytes {
        return Err(NnError::FrameTooLarge {
            actual: payload.len(),
            limit: max_bytes,
        });
    }
    let len = u32::try_from(payload.len())
        .map_err(|_| NnError::Protocol("帧长度溢出 u32".into()))?;
    let mut coalesced = Vec::with_capacity(4 + payload.len());
    coalesced.extend_from_slice(&len.to_be_bytes());
    coalesced.extend_from_slice(payload);
    writer.write_all(&coalesced).await?;
    Ok(())
}

/// 显式长度前缀定界读取（先校验上限再分配内存，抗恶意大包 OOM）。
pub async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > max_bytes {
        return Err(NnError::FrameTooLarge {
            actual: len,
            limit: max_bytes,
        });
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(buf)
}

pub async fn write_control_msg<W: AsyncWrite + Unpin>(
    writer: &mut W,
    msg: &ControlMsg,
) -> Result<()> {
    let payload = serde_json::to_vec(msg)?;
    write_frame(writer, &payload, MAX_CONTROL_FRAME_BYTES).await
}

pub async fn read_control_msg<R: AsyncRead + Unpin>(reader: &mut R) -> Result<ControlMsg> {
    let payload = read_frame(reader, MAX_CONTROL_FRAME_BYTES).await?;
    Ok(serde_json::from_slice(&payload)?)
}

/// 极速二进制输入包（52 字节定长头 + 可选 IME UTF-8 载荷）：
/// - 零 JSON 序列化、零堆分配、零 ACK 阻塞；
/// - `MouseMove` 走 QUIC RFC 9221 不可靠 Datagram（零队头阻塞）；
/// - 点击/键盘/滚轮/IME 走最高优先级独立 `StreamKind::Input` 单向流（有序可靠、零阻塞）。
#[derive(Debug, Clone)]
pub struct FastInputPacket {
    pub session_epoch: u64,
    pub window_epoch: u64,
    pub geometry_epoch: u64,
    pub input_seq: u64,
    pub action: InputAction,
}

pub const FAST_INPUT_MAGIC: u8 = 0x49;
pub const FAST_INPUT_HEADER_LEN: usize = 52;
pub const MAX_FAST_IME_BYTES: usize = 4096;

impl FastInputPacket {
    /// 编码固定 52 字节二进制头（非 IME 事件直接栈上完成，零堆分配）。
    pub fn encode_header(&self) -> Result<([u8; FAST_INPUT_HEADER_LEN], Option<&[u8]>)> {
        let mut buf = [0u8; FAST_INPUT_HEADER_LEN];
        buf[0] = FAST_INPUT_MAGIC;
        let (kind, btn, a, b, c, d, extra): (u8, u8, u32, u32, u32, u32, Option<&[u8]>) =
            match &self.action {
                InputAction::KeyDown { scancode } => (1, 0, *scancode, 0, 0, 0, None),
                InputAction::KeyUp { scancode } => (2, 0, *scancode, 0, 0, 0, None),
                InputAction::MouseMove { norm_x, norm_y } => {
                    (3, 0, norm_x.to_bits(), norm_y.to_bits(), 0, 0, None)
                }
                InputAction::MouseDown {
                    button,
                    norm_x,
                    norm_y,
                } => (4, *button, norm_x.to_bits(), norm_y.to_bits(), 0, 0, None),
                InputAction::MouseUp {
                    button,
                    norm_x,
                    norm_y,
                } => (5, *button, norm_x.to_bits(), norm_y.to_bits(), 0, 0, None),
                InputAction::MouseClick {
                    button,
                    norm_x,
                    norm_y,
                } => (6, *button, norm_x.to_bits(), norm_y.to_bits(), 0, 0, None),
                InputAction::Scroll {
                    delta_x,
                    delta_y,
                    norm_x,
                    norm_y,
                } => (
                    7,
                    0,
                    norm_x.to_bits(),
                    norm_y.to_bits(),
                    delta_x.to_bits(),
                    delta_y.to_bits(),
                    None,
                ),
                InputAction::ImeCommit { utf8 } => {
                    let bytes = utf8.as_bytes();
                    if bytes.len() > MAX_FAST_IME_BYTES {
                        return Err(NnError::FrameTooLarge {
                            actual: bytes.len(),
                            limit: MAX_FAST_IME_BYTES,
                        });
                    }
                    (8, 0, 0, 0, bytes.len() as u32, 0, Some(bytes))
                }
            };
        buf[1] = kind;
        buf[2] = btn;
        buf[3] = 0;
        buf[4..12].copy_from_slice(&self.session_epoch.to_be_bytes());
        buf[12..20].copy_from_slice(&self.window_epoch.to_be_bytes());
        buf[20..28].copy_from_slice(&self.geometry_epoch.to_be_bytes());
        buf[28..36].copy_from_slice(&self.input_seq.to_be_bytes());
        buf[36..40].copy_from_slice(&a.to_be_bytes());
        buf[40..44].copy_from_slice(&b.to_be_bytes());
        buf[44..48].copy_from_slice(&c.to_be_bytes());
        buf[48..52].copy_from_slice(&d.to_be_bytes());
        Ok((buf, extra))
    }

    pub fn decode_bytes(raw: &[u8]) -> Result<Self> {
        if raw.len() < FAST_INPUT_HEADER_LEN {
            return Err(NnError::Protocol("快速输入包长度不足".into()));
        }
        if raw[0] != FAST_INPUT_MAGIC {
            return Err(NnError::Protocol(format!("非法快速输入魔数: 0x{:02x}", raw[0])));
        }
        let kind = raw[1];
        let button = raw[2];
        let session_epoch = u64::from_be_bytes(raw[4..12].try_into().unwrap());
        let window_epoch = u64::from_be_bytes(raw[12..20].try_into().unwrap());
        let geometry_epoch = u64::from_be_bytes(raw[20..28].try_into().unwrap());
        let input_seq = u64::from_be_bytes(raw[28..36].try_into().unwrap());
        let a = u32::from_be_bytes(raw[36..40].try_into().unwrap());
        let b = u32::from_be_bytes(raw[40..44].try_into().unwrap());
        let c = u32::from_be_bytes(raw[44..48].try_into().unwrap());
        let d = u32::from_be_bytes(raw[48..52].try_into().unwrap());

        let action = match kind {
            1 => InputAction::KeyDown { scancode: a },
            2 => InputAction::KeyUp { scancode: a },
            3 => InputAction::MouseMove {
                norm_x: f32::from_bits(a),
                norm_y: f32::from_bits(b),
            },
            4 => InputAction::MouseDown {
                button,
                norm_x: f32::from_bits(a),
                norm_y: f32::from_bits(b),
            },
            5 => InputAction::MouseUp {
                button,
                norm_x: f32::from_bits(a),
                norm_y: f32::from_bits(b),
            },
            6 => InputAction::MouseClick {
                button,
                norm_x: f32::from_bits(a),
                norm_y: f32::from_bits(b),
            },
            7 => InputAction::Scroll {
                norm_x: f32::from_bits(a),
                norm_y: f32::from_bits(b),
                delta_x: f32::from_bits(c),
                delta_y: f32::from_bits(d),
            },
            8 => {
                let len = c as usize;
                if len > MAX_FAST_IME_BYTES || raw.len() < FAST_INPUT_HEADER_LEN + len {
                    return Err(NnError::Protocol("快速 IME 载荷长度非法".into()));
                }
                let utf8 = String::from_utf8(raw[FAST_INPUT_HEADER_LEN..FAST_INPUT_HEADER_LEN + len].to_vec())
                    .map_err(|_| NnError::Protocol("IME UTF-8 非法".into()))?;
                InputAction::ImeCommit { utf8 }
            }
            other => return Err(NnError::Protocol(format!("未知快速输入类型: {other}"))),
        };

        Ok(Self {
            session_epoch,
            window_epoch,
            geometry_epoch,
            input_seq,
            action,
        })
    }
}

pub async fn write_fast_input<W: AsyncWrite + Unpin>(
    writer: &mut W,
    pkt: &FastInputPacket,
) -> Result<()> {
    let (hdr, extra) = pkt.encode_header()?;
    if let Some(bytes) = extra {
        let mut buf = Vec::with_capacity(FAST_INPUT_HEADER_LEN + bytes.len());
        buf.extend_from_slice(&hdr);
        buf.extend_from_slice(bytes);
        writer.write_all(&buf).await?;
    } else {
        writer.write_all(&hdr).await?;
    }
    Ok(())
}

pub async fn read_fast_input<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<FastInputPacket>> {
    let mut first = [0u8; 1];
    match reader.read(&mut first).await? {
        0 => return Ok(None),
        1 => {}
        _ => unreachable!(),
    }
    let mut hdr = [0u8; FAST_INPUT_HEADER_LEN];
    hdr[0] = first[0];
    reader.read_exact(&mut hdr[1..]).await?;
    if hdr[1] == 8 {
        let len = u32::from_be_bytes(hdr[44..48].try_into().unwrap()) as usize;
        if len > MAX_FAST_IME_BYTES {
            return Err(NnError::FrameTooLarge {
                actual: len,
                limit: MAX_FAST_IME_BYTES,
            });
        }
        let mut full = Vec::with_capacity(FAST_INPUT_HEADER_LEN + len);
        full.extend_from_slice(&hdr);
        let old = full.len();
        full.resize(old + len, 0);
        reader.read_exact(&mut full[old..]).await?;
        Ok(Some(FastInputPacket::decode_bytes(&full)?))
    } else {
        Ok(Some(FastInputPacket::decode_bytes(&hdr)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn framing_handles_concatenated_and_partial_reads() {
        let (mut tx, mut rx) = duplex(64);
        let m1 = ControlMsg::Ping { seq: 1, sent_at_us: 100 };
        let m2 = ControlMsg::Pong { seq: 2, echo_sent_at_us: 200 };

        let writer = tokio::spawn(async move {
            write_stream_kind(&mut tx, StreamKind::Control).await.unwrap();
            write_control_msg(&mut tx, &m1).await.unwrap();
            write_control_msg(&mut tx, &m2).await.unwrap();
        });

        assert_eq!(read_stream_kind(&mut rx).await.unwrap(), StreamKind::Control);
        match read_control_msg(&mut rx).await.unwrap() {
            ControlMsg::Ping { seq, .. } => assert_eq!(seq, 1),
            other => panic!("unexpected: {other:?}"),
        }
        match read_control_msg(&mut rx).await.unwrap() {
            ControlMsg::Pong { seq, .. } => assert_eq!(seq, 2),
            other => panic!("unexpected: {other:?}"),
        }
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn framing_rejects_oversized_frame_before_alloc() {
        let (mut tx, mut rx) = duplex(64);
        let huge_len: u32 = (MAX_CONTROL_FRAME_BYTES as u32) + 1;
        tx.write_all(&huge_len.to_be_bytes()).await.unwrap();
        let err = read_frame(&mut rx, MAX_CONTROL_FRAME_BYTES).await.unwrap_err();
        assert!(matches!(err, NnError::FrameTooLarge { .. }));
    }

    #[tokio::test]
    async fn fast_input_binary_roundtrip_handles_mouse_key_and_ime() {
        let (mut tx, mut rx) = duplex(512);
        let p1 = FastInputPacket {
            session_epoch: 7,
            window_epoch: 100,
            geometry_epoch: 2,
            input_seq: 42,
            action: InputAction::MouseMove { norm_x: 0.25, norm_y: 0.75 },
        };
        let p2 = FastInputPacket {
            session_epoch: 7,
            window_epoch: 100,
            geometry_epoch: 2,
            input_seq: 43,
            action: InputAction::ImeCommit { utf8: "你好NNRemote".into() },
        };
        let (hdr, extra) = p1.encode_header().unwrap();
        assert!(extra.is_none());
        let dgram = FastInputPacket::decode_bytes(&hdr).unwrap();
        assert_eq!(dgram.input_seq, 42);

        write_fast_input(&mut tx, &p1).await.unwrap();
        write_fast_input(&mut tx, &p2).await.unwrap();
        drop(tx);

        let r1 = read_fast_input(&mut rx).await.unwrap().unwrap();
        let r2 = read_fast_input(&mut rx).await.unwrap().unwrap();
        assert!(read_fast_input(&mut rx).await.unwrap().is_none());
        assert_eq!(r1.input_seq, 42);
        match r2.action {
            InputAction::ImeCommit { utf8 } => assert_eq!(utf8, "你好NNRemote"),
            other => panic!("unexpected {other:?}"),
        }
    }
}
