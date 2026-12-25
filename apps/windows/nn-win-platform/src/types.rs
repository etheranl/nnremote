//! 跨平台中立的平台层 DTO 与接口类型（使 Windows 原生子系统在 macOS/Linux 上也可做接口编译与单元测试）。

use bytes::Bytes;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum WinResolutionMode {
    #[default]
    KeepHost,
    MatchClient,
    Preset1080p,
    Preset1440p,
    Preset4k,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum WinViewScaleMode {
    #[default]
    Fit,
    Fill,
    Original,
}

impl WinViewScaleMode {
    pub fn as_u8(self) -> u8 {
        match self {
            Self::Fit => 0,
            Self::Fill => 1,
            Self::Original => 2,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Fill,
            2 => Self::Original,
            _ => Self::Fit,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinDisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinDisplayModesView {
    pub display_index: u32,
    pub supported: bool,
    pub current_width: u32,
    pub current_height: u32,
    pub current_refresh_hz: u32,
    pub native_width: u32,
    pub native_height: u32,
    pub modes: Vec<WinDisplayMode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WinPolicyKind {
    PublicP2P,
    LanAndTailnet,
    TailnetOnly,
    AllowSelfHostedWan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WinCodecKind {
    H264,
    Hevc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorKind {
    Arrow,
    IBeam,
    Pointer,
    ResizeEW,
    ResizeNS,
    Crosshair,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinInsets {
    pub left: u16,
    pub top: u16,
    pub right: u16,
    pub bottom: u16,
}

/// Windows 枚举出的单个窗口描述（含 DWM 真实内容边界、DPI、受保护内容标志）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WinWindowInfo {
    pub hwnd: u64,
    pub owner_hwnd: Option<u64>,
    pub pid: u32,
    pub title: String,
    pub rect: WinRect,
    pub insets: WinInsets,
    pub scale: f32,
    pub minimized: bool,
    pub protected_content: bool,
}

/// 硬件编码输出的 Annex-B 压缩访问单元。
#[derive(Debug, Clone)]
pub struct EncodedPacket {
    pub is_idr: bool,
    pub pts_us: u64,
    pub codec: WinCodecKind,
    pub coded_width: u16,
    pub coded_height: u16,
    pub visible_width: u16,
    pub visible_height: u16,
    pub annex_b: Bytes,
}

/// 解码后的帧像素载荷：
/// - 优先原生 `Nv12`（零 CPU YUV->RGB 转换，显存上传带宽直降 62.5%，交由 D3D11 VideoProcessor GPU 硬件直转）；
/// - 兼容回退 `Bgra`（供 RGB32 解码器或无 GPU 时的 GDI 回退渲染）。
#[derive(Debug, Clone)]
pub enum DecodedPixelFormat {
    Nv12 {
        coded_width: u32,
        coded_height: u32,
        data: Vec<u8>,
    },
    Bgra {
        stride: u32,
        data: Vec<u8>,
    },
}

/// 解码后的渲染帧（供 D3D11 SwapChain 硬件 NV12/BGRA 直接呈现）。
#[derive(Debug, Clone)]
pub struct DecodedBgraFrame {
    pub width: u32,
    pub height: u32,
    pub format: DecodedPixelFormat,
}

/// 控制端采集或 Host 侧注入的规范化键鼠事件（键盘已规范为 USB HID Usage Page 0x07）。
#[derive(Debug, Clone)]
pub enum RemoteInputPacket {
    KeyDown { hid: u32 },
    KeyUp { hid: u32 },
    MouseMove { norm_x: f32, norm_y: f32 },
    MouseDown { button: u8, norm_x: f32, norm_y: f32 },
    MouseUp { button: u8, norm_x: f32, norm_y: f32 },
    Scroll { delta_x: f32, delta_y: f32, norm_x: f32, norm_y: f32 },
    ImeCommit { utf8: String },
}

/// 独立远端窗口向引擎上报的事件。
#[derive(Debug, Clone)]
pub enum RemoteWindowEvent {
    Input {
        window_epoch: u64,
        event: RemoteInputPacket,
    },
    Resized {
        window_epoch: u64,
        logical_width: u32,
        logical_height: u32,
    },
    Closed {
        window_epoch: u64,
    },
    FilesDropped {
        window_epoch: u64,
        paths: Vec<String>,
    },
}

/// Windows 原生控制中心界面发向后台引擎的操作命令。
#[derive(Debug, Clone)]
pub enum UiCommand {
    StartHost {
        policy: WinPolicyKind,
        relay_url: String,
        udp_port: u16,
        read_only: bool,
        clipboard_sync: bool,
    },
    StopHost,
    ReissueTicket {
        read_only: bool,
    },
    RefreshHostWindows,
    RevokeController {
        controller_id: String,
    },
    ConnectWithTicket {
        policy: WinPolicyKind,
        relay_url: String,
        ticket: String,
        clipboard_sync: bool,
    },
    ConnectPersisted {
        policy: WinPolicyKind,
        relay_url: String,
        host_id: String,
        clipboard_sync: bool,
    },
    DisconnectController,
    RefreshRemoteWindows,
    OpenRemoteWindow {
        window_id: u64,
        title: String,
        width: u32,
        height: u32,
    },
    OpenFullDisplay,
    SetClipboardSync(bool),
    SetAudioEnabled(bool),
    SetAutoReconnect(bool),
    SetAutoStartHost(bool),
    SendFile {
        path: String,
    },
    SetRemoteDisplayScale {
        display_index: u32,
        scale_pct: u32,
    },
    SetRemoteDisplayMode {
        display_index: u32,
        width: u32,
        height: u32,
        refresh_hz: u32,
        restore_on_disconnect: bool,
    },
    MatchClientResolution,
    SetSessionDisplayPrefs {
        resolution_mode: WinResolutionMode,
        restore_on_disconnect: bool,
        view_scale_mode: WinViewScaleMode,
        target_fps: u32,
        max_bitrate_mbps: u32,
        show_remote_cursor: bool,
    },
    Shutdown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinDisplayScaleView {
    pub display_index: u32,
    pub supported: bool,
    pub current_scale_pct: u32,
    pub recommended_scale_pct: u32,
    pub supported_scales_pct: Vec<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct KnownHostView {
    pub host_id: String,
    pub label: String,
}

#[derive(Debug, Clone, Default)]
pub struct AuthorizedControllerView {
    pub controller_id: String,
    pub label: String,
    pub revoked: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RemoteWindowView {
    pub window_id: u64,
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub minimized: bool,
    pub protected_content: bool,
}

/// 引擎推送给控制中心界面的状态快照。
#[derive(Debug, Clone, Default)]
pub struct UiSnapshot {
    pub host_running: bool,
    pub host_endpoint_id: String,
    pub host_udp_port: u16,
    pub host_nat_diag_code: String,
    pub host_portmapper_enabled: bool,
    pub current_ticket: String,
    pub authorized_controllers: Vec<AuthorizedControllerView>,
    pub controller_connected: bool,
    pub reconnecting: bool,
    pub audio_enabled: bool,
    pub auto_reconnect: bool,
    pub auto_start_host: bool,
    pub path_badge: String,
    pub ctrl_nat_diag_code: String,
    pub known_hosts: Vec<KnownHostView>,
    pub remote_windows: Vec<RemoteWindowView>,
    pub remote_display_scale: WinDisplayScaleView,
    pub remote_display_modes: WinDisplayModesView,
    pub resolution_mode: WinResolutionMode,
    pub restore_display_on_disconnect: bool,
    pub view_scale_mode: WinViewScaleMode,
    pub target_fps: u32,
    pub max_bitrate_mbps: u32,
    pub show_remote_cursor: bool,
    pub last_received_file: Option<String>,
    pub status_text: String,
}

/// 跨平台通用硬件键码规格（与 `nn_core::keymap::WinKeySpec` 一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WinHwKey {
    pub vk: u16,
    pub scan: u16,
    pub extended: bool,
}
