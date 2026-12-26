use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use iroh::endpoint::{presets, BindOpts, Connection, PortmapperConfig, QuicTransportConfig, RecvStream};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, TransportAddr, Watcher};
use noq_proto::congestion::{Bbr3Config, CubicConfig};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::{info, warn};

use crate::abr::{AbrController, AbrObservation};
use crate::audio::{write_audio_packet, AudioPacket};
use crate::error::{NnError, Result};
use crate::fec::{
    encode_au_to_fec_datagrams_with_mtu, FecFrameReassembler, FecShardHeader, FEC_DATAGRAM_MAGIC,
    MAX_FEC_FRAME_BYTES,
};
use crate::file_transfer::{
    default_downloads_dir, receive_file_stream, send_file_stream, FileTransferHeader,
    ReceivedFileInfo,
};
use crate::identity::{
    compute_channel_binding_proof, compute_reconnect_binding_proof, constant_time_eq,
    now_unix_secs, DeviceIdentity, PairingTicket, PermissionMask, TicketRegistry, TrustStore,
};
use crate::media::{
    negotiate_video_profile, read_video_frame, read_video_segment_header, write_video_frame,
    write_video_frame_with_buf, write_video_segment_header, EncodedAccessUnit, FrameKind,
    NegotiatedVideoProfile, VideoCodec, VideoReceiverHub, VideoSegmentHeader,
    VIDEO_RESET_STALE_SEGMENT,
};
use crate::policy::{
    compact_ticket_addrs, discover_bind_targets, extract_allowed_direct_addrs, NetworkPolicy,
};
use crate::proto::{
    read_control_msg, read_fast_input, read_stream_kind, write_control_msg, write_fast_input,
    write_stream_kind, AuthMode, CodecCapabilities, ControlMsg, DisplayModesInfo,
    DisplayScaleInfo, FastInputPacket, InputAction, StreamKind, StreamPreferences, ALPN,
    MAX_CONTROL_FRAME_BYTES, PROTOCOL_MAJOR, PROTOCOL_MINOR, TLS_EXPORTER_LABEL,
};
use crate::session::{EpochStamp, SessionAuthority};
use crate::window::{ContentInsets, CursorShapeUpdate, ShareScope, WindowGeometryAck, WindowNode};

/// QUIC 流发送优先级（高优先级流在拥塞窗口受限时永远先于低优先级流发出：输入 > 控制 > 音频 > 视频 > 批量）。
pub const STREAM_PRIORITY_INPUT: i32 = 120;
pub const STREAM_PRIORITY_CONTROL: i32 = 100;
pub const STREAM_PRIORITY_AUDIO: i32 = 90;
pub const STREAM_PRIORITY_VIDEO: i32 = 10;
pub const STREAM_PRIORITY_BULK: i32 = -10;

/// QUIC 拥塞控制模式（默认 `Bbr3`，保留 `Cubic` 供 Phase 0 对照基准）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CongestionMode {
    Cubic,
    Bbr3,
}

/// 单条闭合 GOP 视频分段流接收统计。
#[derive(Debug, Clone)]
pub struct SegmentRxSummary {
    pub window_epoch: u64,
    pub segment_id: u64,
    pub frames_delivered: u64,
    pub ended_by_reset: bool,
}

/// `NnEndpoint` 启动选项（支持切换拥塞控制算法与可选固定 UDP 监听端口）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndpointBindOptions {
    pub congestion: CongestionMode,
    /// 可选固定 UDP 监听端口（`0` = 系统自动分配；非零如 `8000` 便于路由器端口转发，实现类似 Parsec 的 100% 稳定直连）。
    pub udp_port: u16,
}

impl Default for EndpointBindOptions {
    fn default() -> Self {
        Self {
            congestion: CongestionMode::Bbr3,
            udp_port: 0,
        }
    }
}

/// 实时路径观测快照（用于 D2 实证直连 vs 中继，不靠 IP 瞎猜）。
#[derive(Debug, Clone, Serialize)]
pub struct PathSnapshot {
    pub remote_addr: String,
    pub is_selected: bool,
    pub is_direct_ip: bool,
    pub is_relay: bool,
    pub rtt_ms: f64,
}

/// 被控端（Host）当前实时连入的一条控制端会话信息（供被控端界面与浮动状态条展示来源设备、网速与延迟，支持一键踢断）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ActiveSessionInfo {
    pub session_id: u64,
    pub peer_id: String,
    pub client_label: String,
    pub remote_addr: String,
    pub is_relay: bool,
    pub rtt_ms: f64,
    pub read_only: bool,
    pub connected_at_unix_s: u64,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub tx_bps: u64,
    pub rx_bps: u64,
    pub loss_pct: f32,
    pub active_streams: u32,
}

/// 主控端（Controller）实时网络与链路遥测快照（供 Parsec 风格可调节实时性能看板展示真实下行/上行网速、延迟、丢包与估算带宽）。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct SessionTelemetry {
    pub is_relay: bool,
    pub remote_addr: String,
    pub rtt_ms: f64,
    pub rx_bps: u64,
    pub tx_bps: u64,
    pub rx_bytes_total: u64,
    pub tx_bytes_total: u64,
    pub loss_pct: f32,
    pub bbr_bandwidth_bps: Option<u64>,
    pub cwnd_bytes: u64,
    pub fec_recovered_frames: u64,
}

/// Parsec 风格 NAT 与传输路径实时诊断报告（用于向普通用户清晰展示直连/中继原因与加速建议）。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct NatDiagnostics {
    pub policy: String,
    pub local_udp_port: u16,
    pub portmapper_enabled: bool,
    pub udp_v4: bool,
    pub udp_v6: bool,
    /// `Some(true)` 表示检测到对称 NAT（不同目标映射不同端口，易回退中继）；`Some(false)` 表示锥形 NAT（易打洞直连）。
    pub symmetric_nat: Option<bool>,
    pub captive_portal: Option<bool>,
    pub global_v4: Option<String>,
    pub global_v6: Option<String>,
    pub preferred_relay: Option<String>,
    /// `"direct"` / `"relay"` / `"standby"`
    pub active_path_kind: String,
    pub active_rtt_ms: Option<f64>,
    /// 机器可读诊断码：`DIRECT_P2P` / `SYMMETRIC_NAT_RELAY` / `UDP_BLOCKED_RELAY` /
    /// `CAPTIVE_PORTAL` / `READY_IPV6_DIRECT` / `READY_CONE_NAT` / `PRIVATE_POLICY_ONLY` /
    /// `RELAY_FALLBACK` / `PROBING`
    pub diag_code: String,
}

pub fn classify_nat_diag_code(
    is_private_policy: bool,
    active_path_kind: &str,
    has_report: bool,
    udp_v4: bool,
    udp_v6: bool,
    symmetric_nat: Option<bool>,
    captive_portal: Option<bool>,
) -> &'static str {
    if active_path_kind == "direct" {
        return "DIRECT_P2P";
    }
    if captive_portal == Some(true) {
        return "CAPTIVE_PORTAL";
    }
    if is_private_policy {
        return "PRIVATE_POLICY_ONLY";
    }
    if active_path_kind == "relay" {
        if symmetric_nat == Some(true) {
            return "SYMMETRIC_NAT_RELAY";
        }
        if has_report && !udp_v4 && !udp_v6 {
            return "UDP_BLOCKED_RELAY";
        }
        return "RELAY_FALLBACK";
    }
    if symmetric_nat == Some(true) {
        return "SYMMETRIC_NAT_RELAY";
    }
    if has_report && !udp_v4 && !udp_v6 {
        return "UDP_BLOCKED_RELAY";
    }
    if udp_v6 {
        return "READY_IPV6_DIRECT";
    }
    if udp_v4 {
        return "READY_CONE_NAT";
    }
    "PROBING"
}

/// 包装单 `iroh::Endpoint` 与本地网络策略。
pub struct NnEndpoint {
    endpoint: Endpoint,
    policy: NetworkPolicy,
    bound_addrs: Vec<SocketAddr>,
    portmapper_enabled: bool,
}

impl NnEndpoint {
    pub async fn bind(identity: &DeviceIdentity, policy: NetworkPolicy) -> Result<Self> {
        Self::bind_with_options(identity, policy, EndpointBindOptions::default()).await
    }

    pub async fn bind_with_port(
        identity: &DeviceIdentity,
        policy: NetworkPolicy,
        udp_port: u16,
    ) -> Result<Self> {
        Self::bind_with_options(
            identity,
            policy,
            EndpointBindOptions {
                udp_port,
                ..Default::default()
            },
        )
        .await
    }

    /// 按 `docs/ARCHITECTURE.md §3.1` 从 `presets::Minimal` 构建受策略硬约束的单 `iroh::Endpoint`，
    /// 并支持显式切换 `CUBIC` / `BBR3` 拥塞控制（同时放宽并发单向流上限供多窗口闭合 GOP 使用）。
    pub async fn bind_with_congestion(
        identity: &DeviceIdentity,
        policy: NetworkPolicy,
        congestion: CongestionMode,
    ) -> Result<Self> {
        Self::bind_with_options(
            identity,
            policy,
            EndpointBindOptions {
                congestion,
                udp_port: 0,
            },
        )
        .await
    }

    /// 构建受网络策略硬约束的单 `iroh::Endpoint`：
    /// - 公网模式（`PublicP2P` / `AllowSelfHostedWan`）自动开启 UPnP / NAT-PMP / PCP `portmapper` 并支持可选固定 UDP 端口；
    /// - 私网隔离模式（`TailnetOnly` / `LanAndTailnet` / `LoopbackOnly`）强制禁用 `portmapper` 与一切外网探测（Fail-Closed）。
    pub async fn bind_with_options(
        identity: &DeviceIdentity,
        policy: NetworkPolicy,
        bind_opts: EndpointBindOptions,
    ) -> Result<Self> {
        // 超低延迟远控 QUIC 传输参数调优：
        // - `initial_rtt = 15ms`：跳过 RFC 默认 333ms 慢启动估测；
        // - `16 MiB` 发送/接收流控窗口 + `8 MiB` 单流窗口：杜绝 4K60/120Hz 突发流控停顿；
        // - `256 KiB` RFC 9221 Datagram 缓冲：支撑零队头阻塞的 1000Hz 鼠标移动；
        // - `5s` NAT 保活心跳：防止移动网络/CGNAT 映射静默老化断连。
        let mut qcfg = QuicTransportConfig::builder()
            .max_concurrent_uni_streams(256u32.into())
            .max_concurrent_bidi_streams(64u32.into())
            .initial_rtt(Duration::from_millis(15))
            .stream_receive_window((8u32 * 1024 * 1024).into())
            .receive_window((16u32 * 1024 * 1024).into())
            .send_window(16 * 1024 * 1024)
            .keep_alive_interval(Duration::from_secs(5))
            .datagram_receive_buffer_size(Some(256 * 1024))
            .datagram_send_buffer_size(256 * 1024);
        qcfg = match bind_opts.congestion {
            CongestionMode::Cubic => {
                qcfg.congestion_controller_factory(Arc::new(CubicConfig::default()))
            }
            CongestionMode::Bbr3 => {
                qcfg.congestion_controller_factory(Arc::new(Bbr3Config::default()))
            }
        };

        let mut builder = match &policy {
            NetworkPolicy::PublicP2P => Endpoint::builder(presets::N0),
            _ => Endpoint::builder(presets::Minimal),
        }
        .secret_key(identity.secret_key())
        .alpns(vec![ALPN.to_vec()])
        .transport_config(qcfg.build());

        let portmapper_enabled = match &policy {
            NetworkPolicy::TailnetOnly
            | NetworkPolicy::LanAndTailnet
            | NetworkPolicy::LoopbackOnly => {
                let targets = discover_bind_targets(&policy)?;
                builder = builder
                    .clear_ip_transports()
                    .clear_relay_transports()
                    .relay_mode(RelayMode::Disabled)
                    .portmapper_config(PortmapperConfig::Disabled);

                for target in targets {
                    let opts = BindOpts::default()
                        .set_prefix_len(target.prefix_len)
                        .set_is_default_route(false)
                        .set_is_required(false);
                    builder = builder
                        .bind_addr_with_opts(SocketAddr::new(target.ip, bind_opts.udp_port), opts)
                        .map_err(|e| {
                            NnError::Transport(format!(
                                "绑定受限网卡 {} ({}/{}) 失败: {e}",
                                target.interface_name, target.ip, target.prefix_len
                            ))
                        })?;
                }
                false
            }
            NetworkPolicy::AllowSelfHostedWan { .. } => {
                let relays = policy.parsed_relay_urls()?;
                if relays.is_empty() {
                    builder = builder
                        .clear_relay_transports()
                        .relay_mode(RelayMode::Disabled);
                } else {
                    let relay_map = RelayMap::from_iter(relays);
                    builder = builder.relay_mode(RelayMode::Custom(relay_map));
                }
                builder = builder.portmapper_config(PortmapperConfig::default());
                if bind_opts.udp_port > 0 {
                    builder = builder
                        .clear_ip_transports()
                        .bind_addr(SocketAddr::new(
                            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                            bind_opts.udp_port,
                        ))
                        .map_err(|e| {
                            NnError::Transport(format!(
                                "绑定固定 IPv4 UDP 端口 {} 失败: {e}",
                                bind_opts.udp_port
                            ))
                        })?
                        .bind_addr_with_opts(
                            SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), bind_opts.udp_port),
                            BindOpts::default().set_is_required(false),
                        )
                        .map_err(|e| {
                            NnError::Transport(format!(
                                "绑定固定 IPv6 UDP 端口 {} 失败: {e}",
                                bind_opts.udp_port
                            ))
                        })?;
                }
                true
            }
            NetworkPolicy::PublicP2P => {
                // presets::N0 已自动配置全球免费 RelayMode::Default + Pkarr/DNS 加密地址发现 + UDP 打洞直连。
                // 开启 portmapper (UPnP / NAT-PMP / PCP) 自动为家用路由器开洞，拉齐并超越 Parsec 家用直连率。
                builder = builder.portmapper_config(PortmapperConfig::default());
                if bind_opts.udp_port > 0 {
                    builder = builder
                        .clear_ip_transports()
                        .bind_addr(SocketAddr::new(
                            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                            bind_opts.udp_port,
                        ))
                        .map_err(|e| {
                            NnError::Transport(format!(
                                "绑定固定 IPv4 UDP 端口 {} 失败: {e}",
                                bind_opts.udp_port
                            ))
                        })?
                        .bind_addr_with_opts(
                            SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), bind_opts.udp_port),
                            BindOpts::default().set_is_required(false),
                        )
                        .map_err(|e| {
                            NnError::Transport(format!(
                                "绑定固定 IPv6 UDP 端口 {} 失败: {e}",
                                bind_opts.udp_port
                            ))
                        })?;
                }
                true
            }
        };

        let endpoint = builder
            .bind()
            .await
            .map_err(|e| NnError::Transport(format!("启动 iroh::Endpoint 失败: {e}")))?;

        // 启用 Relay 的策略（PublicP2P / 自建 WAN 中继）短暂等待最多 2.5s 完成最近 Home Relay 握手，
        // 若当前无外网（纯离线局域网）则优雅超时继续，绝不阻塞局域网直连。
        if policy.allow_relays() {
            let _ = tokio::time::timeout(Duration::from_millis(2500), endpoint.online()).await;
        }

        let bound_addrs = extract_allowed_direct_addrs(&policy, &endpoint.addr());
        if bound_addrs.is_empty() && !policy.allow_relays() {
            endpoint.close().await;
            return Err(NnError::PolicyDenied(format!(
                "按策略 {} 绑定后无可用监听地址（Fail-Closed）",
                policy.name()
            )));
        }

        Ok(Self {
            endpoint,
            policy,
            bound_addrs,
            portmapper_enabled,
        })
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    pub fn policy(&self) -> &NetworkPolicy {
        &self.policy
    }

    pub fn allowed_direct_addrs(&self) -> &[SocketAddr] {
        &self.bound_addrs
    }

    pub fn portmapper_enabled(&self) -> bool {
        self.portmapper_enabled
    }

    /// 返回当前实际绑定的本地 UDP 监听端口（优先 IPv4）。
    pub fn local_udp_port(&self) -> u16 {
        let sockets = self.endpoint.bound_sockets();
        sockets
            .iter()
            .find(|s| s.is_ipv4())
            .or_else(|| sockets.first())
            .map(|s| s.port())
            .unwrap_or(0)
    }

    /// 采集实时 NAT / UPnP / IPv6 / 活动路径诊断报告。
    pub fn nat_diagnostics(&self, paths: Option<&[PathSnapshot]>) -> NatDiagnostics {
        let report = self.endpoint.net_report().get();
        let selected = paths.and_then(|list| {
            list.iter()
                .find(|p| p.is_selected)
                .or_else(|| list.first())
        });
        let (active_path_kind, active_rtt_ms) = match selected {
            Some(p) if p.is_direct_ip => ("direct".to_string(), Some(p.rtt_ms)),
            Some(p) if p.is_relay => ("relay".to_string(), Some(p.rtt_ms)),
            _ => ("standby".to_string(), None),
        };
        let is_private_policy = matches!(
            self.policy,
            NetworkPolicy::TailnetOnly | NetworkPolicy::LanAndTailnet | NetworkPolicy::LoopbackOnly
        );
        let (udp_v4, udp_v6, symmetric_nat, captive_portal, global_v4, global_v6, preferred_relay) =
            match report.as_ref() {
                Some(r) => (
                    r.udp_v4,
                    r.udp_v6,
                    r.mapping_varies_by_dest(),
                    r.captive_portal,
                    r.global_v4.map(|a| a.to_string()),
                    r.global_v6.map(|a| a.to_string()),
                    r.preferred_relay.as_ref().map(ToString::to_string),
                ),
                None => (false, false, None, None, None, None, None),
            };
        let diag_code = classify_nat_diag_code(
            is_private_policy,
            &active_path_kind,
            report.is_some(),
            udp_v4,
            udp_v6,
            symmetric_nat,
            captive_portal,
        )
        .to_string();

        NatDiagnostics {
            policy: self.policy.name().to_string(),
            local_udp_port: self.local_udp_port(),
            portmapper_enabled: self.portmapper_enabled,
            udp_v4,
            udp_v6,
            symmetric_nat,
            captive_portal,
            global_v4,
            global_v6,
            preferred_relay,
            active_path_kind,
            active_rtt_ms,
            diag_code,
        }
    }

    /// 签发符合当前策略的一次性带外配对票据。
    pub fn issue_ticket(
        &self,
        ttl_secs: u64,
        permissions: PermissionMask,
    ) -> Result<PairingTicket> {
        let live_addr = self.endpoint.addr();
        let mut direct_addrs = extract_allowed_direct_addrs(&self.policy, &live_addr);
        if direct_addrs.is_empty() {
            direct_addrs = self.bound_addrs.clone();
        }
        direct_addrs = compact_ticket_addrs(&direct_addrs);
        let relay_urls = match &self.policy {
            NetworkPolicy::AllowSelfHostedWan { relay_urls } => relay_urls.clone(),
            NetworkPolicy::PublicP2P => live_addr
                .relay_urls()
                .take(1)
                .map(ToString::to_string)
                .collect(),
            _ => Vec::new(),
        };
        Ok(PairingTicket::issue(
            self.id(),
            ttl_secs,
            permissions,
            direct_addrs,
            relay_urls,
        ))
    }

    /// 导出 RFC 9266 `tls-exporter` 通道绑定材料（不依赖 X.509 叶证书）。
    pub fn export_channel_binding(conn: &Connection) -> Result<[u8; 32]> {
        let mut out = [0u8; 32];
        conn.export_keying_material(&mut out, TLS_EXPORTER_LABEL, &[])
            .map_err(|e| NnError::Transport(format!("导出 TLS 通道绑定密钥失败: {e:?}")))?;
        Ok(out)
    }

    /// 读取当前 QUIC 连接全部候选路径与实际选中路径（直连 / Relay + RTT）。
    pub fn inspect_paths(conn: &Connection) -> Vec<PathSnapshot> {
        conn.paths()
            .iter()
            .map(|p| {
                let remote_addr = match p.remote_addr() {
                    TransportAddr::Ip(sock) => format!("ip:{sock}"),
                    TransportAddr::Relay(url) => format!("relay:{url}"),
                    other => format!("{other:?}"),
                };
                PathSnapshot {
                    remote_addr,
                    is_selected: p.is_selected(),
                    is_direct_ip: p.is_ip(),
                    is_relay: p.is_relay(),
                    rtt_ms: p.rtt().as_secs_f64() * 1000.0,
                }
            })
            .collect()
    }

    pub async fn close(self) {
        self.endpoint.close().await;
    }
}

/// 原生平台宿主回调（由 macOS Swift / Windows 原生壳实现）。
pub trait HostHooks: Send + Sync {
    fn on_subscribe(&self, _window_epoch: u64, _scope: ShareScope, _profile: &NegotiatedVideoProfile) {}
    fn on_unsubscribe(&self, _window_epoch: u64) {}
    fn on_resize(&self, _window_epoch: u64, _logical_width: u32, _logical_height: u32) {}
    fn on_keyframe_requested(&self, _window_epoch: u64, _due_to_congestion: bool) {}
    fn on_input(&self, _window_epoch: u64, _geometry_epoch: u64, _action: &InputAction) {}
    fn on_release_keys(&self, _scancodes: &[u32]) {}
    fn on_clipboard_text(&self, _text_utf8: &str) {}
    /// Trendline ABR + BBR3 实时码率与弱网 FEC 冗余调整建议（硬件编码器热调码率，零重建）。
    fn on_bitrate_target(&self, _bitrate_bps: u32, _fec_redundancy_pct: u8) {}
    /// 控制端发来的加密文件传输完成并已通过 BLAKE3 校验原子落盘。
    fn on_file_received(&self, _info: &ReceivedFileInfo) {}
    /// 查询 Host 指定显示器的 DPI 缩放倍率与支持列表（Windows 原生支持；非 Windows 默认返回 `supported = false`）。
    fn on_get_display_scale(&self, display_index: u32) -> DisplayScaleInfo {
        DisplayScaleInfo {
            display_index,
            supported: false,
            ..Default::default()
        }
    }
    /// 请求切换 Host 指定显示器的 DPI 缩放倍率（如 100/125/150/175/200）。
    fn on_set_display_scale(
        &self,
        display_index: u32,
        _scale_pct: u32,
    ) -> Result<DisplayScaleInfo> {
        Err(NnError::Protocol(format!(
            "当前 Host 平台不支持切换显示器 {display_index} 缩放倍率"
        )))
    }
    /// 查询 Host 指定显示器可用分辨率与当前分辨率（Windows & macOS 原生支持）。
    fn on_get_display_modes(&self, display_index: u32) -> DisplayModesInfo {
        DisplayModesInfo {
            display_index,
            supported: false,
            ..Default::default()
        }
    }
    /// 切换 Host 指定显示器分辨率（width=0 && height=0 表示恢复原始分辨率）。
    fn on_set_display_mode(
        &self,
        display_index: u32,
        _width: u32,
        _height: u32,
        _refresh_hz: u32,
        _restore_on_disconnect: bool,
    ) -> Result<DisplayModesInfo> {
        Err(NnError::Protocol(format!(
            "当前 Host 平台不支持切换显示器 {display_index} 分辨率"
        )))
    }
    /// 实时应用控制端请求的帧率上限、最大码率与光标模式。
    fn on_set_stream_preferences(&self, _prefs: StreamPreferences) {}
    /// 远端控制端通过鉴权并连入本机时触发：供被控端及时弹出/刷新连入状态提示。
    fn on_session_connected(&self, _info: &ActiveSessionInfo) {}
    /// 远端控制会话断开（正常或异常掉线）时触发：供 Host 自动还原临时修改的分辨率与 DPI 缩放。
    fn on_session_disconnected(&self) {}
}

struct LiveHostSession {
    session_id: u64,
    peer_id: String,
    client_label: String,
    read_only: bool,
    connected_at_unix_s: u64,
    conn: Connection,
    active_streams: Arc<AtomicU32>,
    prev_sample: (Instant, u64, u64, u64, u64),
    last_tx_bps: u64,
    last_rx_bps: u64,
    last_loss_pct: f32,
}

impl LiveHostSession {
    fn snapshot(&mut self) -> ActiveSessionInfo {
        let now = Instant::now();
        let st = self.conn.stats();
        let tx_bytes = st.udp_tx.bytes;
        let rx_bytes = st.udp_rx.bytes;
        let sent_pkts = st.sent_packets;
        let lost_pkts = st.lost_packets;

        let dt = now.saturating_duration_since(self.prev_sample.0).as_secs_f64();
        if dt >= 0.25 {
            let d_tx = tx_bytes.saturating_sub(self.prev_sample.1);
            let d_rx = rx_bytes.saturating_sub(self.prev_sample.2);
            let d_sent = sent_pkts.saturating_sub(self.prev_sample.3);
            let d_lost = lost_pkts.saturating_sub(self.prev_sample.4);
            self.last_tx_bps = ((d_tx as f64) * 8.0 / dt) as u64;
            self.last_rx_bps = ((d_rx as f64) * 8.0 / dt) as u64;
            self.last_loss_pct = if d_sent >= 5 {
                ((d_lost as f32) * 100.0 / (d_sent as f32)).clamp(0.0, 100.0)
            } else {
                0.0
            };
            self.prev_sample = (now, tx_bytes, rx_bytes, sent_pkts, lost_pkts);
        }

        let paths = NnEndpoint::inspect_paths(&self.conn);
        let sel = paths.iter().find(|p| p.is_selected).or_else(|| paths.first());
        let (remote_addr, is_relay, rtt_ms) = sel
            .map(|p| (p.remote_addr.clone(), p.is_relay, p.rtt_ms))
            .unwrap_or_else(|| (String::new(), false, 0.0));

        ActiveSessionInfo {
            session_id: self.session_id,
            peer_id: self.peer_id.clone(),
            client_label: self.client_label.clone(),
            remote_addr,
            is_relay,
            rtt_ms,
            read_only: self.read_only,
            connected_at_unix_s: self.connected_at_unix_s,
            tx_bytes,
            rx_bytes,
            tx_bps: self.last_tx_bps,
            rx_bps: self.last_rx_bps,
            loss_pct: self.last_loss_pct,
            active_streams: self.active_streams.load(Ordering::Relaxed),
        }
    }
}

/// Host 运行时共享状态（严格隔离出站表与入站表、一次性票据核销、单桌面输入租约与实时音视频/推送广播）。
pub struct HostState {
    pub trust: TrustStore,
    pub tickets: TicketRegistry,
    pub authority: SessionAuthority,
    pub host_id: EndpointId,
    pub host_capabilities: CodecCapabilities,
    pub windows: Vec<WindowNode>,
    pub video_tx: tokio::sync::broadcast::Sender<Arc<EncodedAccessUnit>>,
    pub audio_tx: tokio::sync::broadcast::Sender<Arc<AudioPacket>>,
    pub push_tx: tokio::sync::broadcast::Sender<ControlMsg>,
    pub hooks: Option<Arc<dyn HostHooks>>,
    /// 若设置则在一次性票据核销成功后立即落盘 `trust-store.json`，防止断电/强退丢失配对记录。
    pub trust_save_dir: Option<PathBuf>,
    /// 接收控制端发来文件的落盘目录（默认 `~/Downloads/NNRemote`）。
    pub downloads_dir: PathBuf,
    next_session_id: u64,
    active_sessions: HashMap<u64, LiveHostSession>,
}

impl std::fmt::Debug for HostState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostState")
            .field("host_id", &self.host_id)
            .field("windows_len", &self.windows.len())
            .field("active_sessions", &self.active_sessions.len())
            .finish()
    }
}

impl HostState {
    pub fn new(host_id: EndpointId, trust: TrustStore) -> Self {
        let (video_tx, _) = tokio::sync::broadcast::channel(128);
        let (audio_tx, _) = tokio::sync::broadcast::channel(128);
        let (push_tx, _) = tokio::sync::broadcast::channel(64);
        Self {
            trust,
            tickets: TicketRegistry::default(),
            authority: SessionAuthority::default(),
            host_id,
            host_capabilities: CodecCapabilities::default(),
            windows: Vec::new(),
            video_tx,
            audio_tx,
            push_tx,
            hooks: None,
            trust_save_dir: None,
            downloads_dir: default_downloads_dir(),
            next_session_id: 1,
            active_sessions: HashMap::new(),
        }
    }

    /// 返回当前所有实时连入本机的控制端会话列表（按连入时间升序），自动刷新每条连接的实时网速、延迟与路径。
    pub fn active_sessions_snapshot(&mut self) -> Vec<ActiveSessionInfo> {
        let mut out: Vec<ActiveSessionInfo> = self
            .active_sessions
            .values_mut()
            .map(|s| s.snapshot())
            .collect();
        out.sort_by_key(|s| s.session_id);
        out
    }

    /// 主动踢断指定 `session_id` 的在线控制端连接（不吊销长期信任，仅断开当前会话）。
    pub fn disconnect_session(&mut self, session_id: u64) -> bool {
        if let Some(sess) = self.active_sessions.remove(&session_id) {
            sess.conn.close(0u32.into(), b"host_disconnected");
            true
        } else {
            false
        }
    }

    fn register_live_session(
        &mut self,
        peer_id: EndpointId,
        client_label: String,
        read_only: bool,
        conn: Connection,
        active_streams: Arc<AtomicU32>,
    ) -> (u64, ActiveSessionInfo) {
        let sid = self.next_session_id;
        self.next_session_id = self.next_session_id.saturating_add(1);
        let st = conn.stats();
        let mut live = LiveHostSession {
            session_id: sid,
            peer_id: peer_id.to_string(),
            client_label,
            read_only,
            connected_at_unix_s: now_unix_secs(),
            conn,
            active_streams,
            prev_sample: (
                Instant::now(),
                st.udp_tx.bytes,
                st.udp_rx.bytes,
                st.sent_packets,
                st.lost_packets,
            ),
            last_tx_bps: 0,
            last_rx_bps: 0,
            last_loss_pct: 0.0,
        };
        let snap = live.snapshot();
        self.active_sessions.insert(sid, live);
        (sid, snap)
    }

    /// 克隆无锁视频广播发送端（供采集/编码线程 60-120fps 直接发帧，彻底零 Mutex 锁竞争）。
    pub fn video_sender(&self) -> tokio::sync::broadcast::Sender<Arc<EncodedAccessUnit>> {
        self.video_tx.clone()
    }

    /// 克隆无锁系统音频广播发送端（供 macOS SCK Audio / Windows WASAPI 线程零锁推送 20ms 帧）。
    pub fn audio_sender(&self) -> tokio::sync::broadcast::Sender<Arc<AudioPacket>> {
        self.audio_tx.clone()
    }

    /// 克隆无锁下行事件广播发送端（剪贴板与光标形状推送）。
    pub fn push_sender(&self) -> tokio::sync::broadcast::Sender<ControlMsg> {
        self.push_tx.clone()
    }

    /// 推送一帧硬件编码完成的不可变 `EncodedAccessUnit` 给所有已订阅控制端（零拷贝共享 `Arc`）。
    pub fn publish_video_frame(&self, au: Arc<EncodedAccessUnit>) -> usize {
        self.video_tx.send(au).unwrap_or(0)
    }

    /// 推送一帧 20ms 音频包给所有已授权 `PermissionMask::AUDIO` 的控制端。
    pub fn publish_audio_packet(&self, pkt: Arc<AudioPacket>) -> usize {
        self.audio_tx.send(pkt).unwrap_or(0)
    }

    /// 推送 Host 侧剪贴板文本更新（经独立单向推送流下发，绝不与 RPC 控制响应冲突）。
    pub fn publish_clipboard_text(&self, text_utf8: String) -> usize {
        let content_sha256 = *blake3::hash(text_utf8.as_bytes()).as_bytes();
        self.push_tx
            .send(ControlMsg::ClipboardInline {
                mime: "text/plain".into(),
                content_sha256,
                text_utf8,
            })
            .unwrap_or(0)
    }

    /// 推送 Host 侧光标形状更新。
    pub fn publish_cursor_shape(&self, update: CursorShapeUpdate) -> usize {
        self.push_tx.send(ControlMsg::CursorShape(update)).unwrap_or(0)
    }
}

/// 根据 `ShareScope` 生成确定性的 `window_epoch`（支持多窗口 + 整屏同时并发流式传输）。
pub fn scope_to_window_epoch(scope: ShareScope) -> u64 {
    match scope {
        ShareScope::SingleWindow { window_id } => window_id.max(1),
        ShareScope::AuthorizedApp { app_pid } => 0x4000_0000_0000_0000 | (app_pid as u64),
        ShareScope::Display { display_id } => 0x8000_0000_0000_0000 | (display_id as u64),
    }
}

/// 处理单条入站控制连接（D1 + D2 核心验证路径）：
/// 1. 强校验 ALPN、协议主版本、消息定界与上限；
/// 2. 通过 `RFC 9266 tls-exporter` 绑定身份与一次性票据或持久化入站授权；
/// 3. 授权通过前绝不放行输入租约或任何控制操作；
/// 4. 断开连接瞬间 100% 撤销输入租约并释放本会话按下按键。
pub async fn handle_host_connection(
    conn: Connection,
    state: Arc<Mutex<HostState>>,
) -> Result<()> {
    let peer_id = conn.remote_id();
    let tls_exporter = NnEndpoint::export_channel_binding(&conn)?;
    let (mut send, mut recv) = conn
        .accept_bi()
        .await
        .map_err(|e| NnError::Transport(format!("accept_bi 失败: {e}")))?;
    let _ = send.set_priority(STREAM_PRIORITY_CONTROL);

    let kind = read_stream_kind(&mut recv).await?;
    if kind != StreamKind::Control {
        return Err(NnError::Protocol(format!(
            "首条双向流必须为 Control，实际收到 {kind:?}"
        )));
    }

    // 1. Hello 版本与能力协商
    let (client_label, client_caps) = match read_control_msg(&mut recv).await? {
        ControlMsg::Hello {
            major,
            client_label,
            capabilities,
            ..
        } => {
            if major != PROTOCOL_MAJOR {
                let _ = write_control_msg(
                    &mut send,
                    &ControlMsg::Error {
                        message: format!("不兼容的主版本: {major} != {PROTOCOL_MAJOR}"),
                    },
                )
                .await;
                return Err(NnError::Protocol(format!("主版本不兼容: {major}")));
            }
            (client_label, capabilities)
        }
        other => {
            return Err(NnError::Protocol(format!(
                "期望 Hello，收到 {other:?}"
            )));
        }
    };

    let (session_epoch, host_caps) = {
        let guard = state.lock().await;
        (guard.authority.session_epoch(), guard.host_capabilities.clone())
    };

    write_control_msg(
        &mut send,
        &ControlMsg::HelloAck {
            major: PROTOCOL_MAJOR,
            minor: PROTOCOL_MINOR,
            session_epoch,
            max_control_bytes: MAX_CONTROL_FRAME_BYTES as u32,
            capabilities: host_caps.clone(),
        },
    )
    .await?;

    // 2. 双向认证与权限判定（授权通过前禁止任何业务动作）
    let granted_permissions = match read_control_msg(&mut recv).await? {
        ControlMsg::AuthRequest {
            mode,
            requested_permissions,
        } => {
            let mut guard = state.lock().await;
            let host_id = guard.host_id;
            let now = now_unix_secs();

            let auth_res: Result<PermissionMask> = (|| match mode {
                AuthMode::PairingTicket {
                    ticket_id,
                    channel_binding_proof,
                } => {
                    let redeemed = guard.tickets.redeem(
                        &ticket_id,
                        &tls_exporter,
                        &host_id,
                        &peer_id,
                        &channel_binding_proof,
                        now,
                    )?;
                    let effective = PermissionMask::from_bits(
                        redeemed.granted_permissions.bits() & requested_permissions.bits(),
                    );
                    guard.trust.grant_inbound_controller(
                        peer_id,
                        client_label.clone(),
                        redeemed.granted_permissions,
                        None,
                    );
                    if let Some(ref dir) = guard.trust_save_dir {
                        let _ = guard.trust.save(dir);
                    }
                    Ok(effective)
                }
                AuthMode::PersistedTrust {
                    channel_binding_proof,
                } => {
                    let expected =
                        compute_reconnect_binding_proof(&tls_exporter, &host_id, &peer_id);
                    if !constant_time_eq(&expected, &channel_binding_proof) {
                        Err(NnError::Unauthorized("重连通道绑定校验失败".into()))
                    } else {
                        let entry =
                            guard
                                .trust
                                .check_inbound(&peer_id, PermissionMask::VIEW, now)?;
                        Ok(PermissionMask::from_bits(
                            entry.permissions.bits() & requested_permissions.bits(),
                        ))
                    }
                }
            })();

            match auth_res {
                Ok(granted) => {
                    write_control_msg(
                        &mut send,
                        &ControlMsg::AuthResponse {
                            accepted: true,
                            granted_permissions: granted,
                            reason: None,
                        },
                    )
                    .await?;
                    granted
                }
                Err(err) => {
                    let msg = err.to_string();
                    let _ = write_control_msg(
                        &mut send,
                        &ControlMsg::AuthResponse {
                            accepted: false,
                            granted_permissions: PermissionMask::NONE,
                            reason: Some(msg.clone()),
                        },
                    )
                    .await;
                    let _ = send.finish();
                    let _ = tokio::time::timeout(Duration::from_millis(500), conn.closed()).await;
                    return Err(err);
                }
            }
        }
        other => {
            return Err(NnError::Protocol(format!(
                "期望 AuthRequest，收到 {other:?}"
            )));
        }
    };

    info!(%peer_id, ?granted_permissions, "Host 已授权控制端连接");

    let session_active_streams = Arc::new(AtomicU32::new(0));
    let is_read_only = !granted_permissions.contains(PermissionMask::INPUT);
    let (live_session_id, initial_session_info, connect_hooks) = {
        let mut guard = state.lock().await;
        let (sid, info) = guard.register_live_session(
            peer_id,
            client_label.clone(),
            is_read_only,
            conn.clone(),
            Arc::clone(&session_active_streams),
        );
        (sid, info, guard.hooks.clone())
    };
    if let Some(h) = connect_hooks {
        h.on_session_connected(&initial_session_info);
    }

    // 2.5 为已授权连接启动独立多窗口视频分段推送任务（每窗口各自维护闭合 GOP QUIC uni-stream，弱网期叠加 GF(256) FEC Datagram）
    let (mut video_rx, mut audio_rx, mut push_rx, downloads_dir) = {
        let guard = state.lock().await;
        (
            guard.video_tx.subscribe(),
            guard.audio_tx.subscribe(),
            guard.push_tx.subscribe(),
            guard.downloads_dir.clone(),
        )
    };
    let congestion_events = Arc::new(AtomicU32::new(0));
    let active_fec_pct = Arc::new(AtomicU8::new(0));

    let conn_live_video = conn.clone();
    let cong_video = Arc::clone(&congestion_events);
    let fec_video = Arc::clone(&active_fec_pct);
    let video_pump = tokio::spawn(async move {
        // key = window_epoch -> (active_segment_id, SendStream)
        let mut active_streams: HashMap<u64, (u64, iroh::endpoint::SendStream)> = HashMap::new();
        let mut awaiting_idr: HashMap<u64, bool> = HashMap::new();
        // 复用单个 128 KiB 合并写缓冲，消除 60-120fps 视频热路径上的每帧堆分配
        let mut frame_scratch: Vec<u8> = Vec::with_capacity(128 * 1024 + 64);
        let maybe_send_fec = |conn: &Connection, au: &EncodedAccessUnit, fec_pct: u8| {
            if fec_pct == 0 || au.payload.len() > MAX_FEC_FRAME_BYTES {
                return;
            }
            let max_dg = conn.max_datagram_size().unwrap_or(1180);
            if max_dg <= FecShardHeader::WIRE_LEN + 64 {
                return;
            }
            if let Ok(shards) = encode_au_to_fec_datagrams_with_mtu(au, fec_pct, max_dg) {
                for pkt in shards {
                    let _ = conn.send_datagram(pkt);
                }
            }
        };
        loop {
            match video_rx.recv().await {
                Ok(au) => {
                    let w = au.window_epoch;
                    let fec_pct = fec_video.load(Ordering::Relaxed);
                    if au.kind == FrameKind::IdrWithConfig {
                        if let Some((_old_s, mut old_tx)) = active_streams.remove(&w) {
                            let _ = old_tx.finish();
                        }
                        let Ok(mut new_tx) = conn_live_video.open_uni().await else {
                            break;
                        };
                        let _ = new_tx.set_priority(STREAM_PRIORITY_VIDEO);
                        let seg_hdr = VideoSegmentHeader {
                            window_epoch: w,
                            segment_id: au.segment_id,
                            codec: au.codec,
                            codec_config_gen: au.codec_config_gen,
                            coded_width: au.coded_width,
                            coded_height: au.coded_height,
                            visible_width: au.visible_width,
                            visible_height: au.visible_height,
                        };
                        if write_stream_kind(&mut new_tx, StreamKind::VideoSegment)
                            .await
                            .is_err()
                            || write_video_segment_header(&mut new_tx, &seg_hdr)
                                .await
                                .is_err()
                            || write_video_frame_with_buf(&mut new_tx, &au, &mut frame_scratch)
                                .await
                                .is_err()
                        {
                            cong_video.fetch_add(1, Ordering::Relaxed);
                            let _ = new_tx.reset(VIDEO_RESET_STALE_SEGMENT.into());
                            awaiting_idr.insert(w, true);
                            continue;
                        }
                        maybe_send_fec(&conn_live_video, &au, fec_pct);
                        active_streams.insert(w, (au.segment_id, new_tx));
                        awaiting_idr.insert(w, false);
                    } else if !awaiting_idr.get(&w).copied().unwrap_or(true) {
                        let mut failed = false;
                        if let Some((cur_s, tx)) = active_streams.get_mut(&w) {
                            if *cur_s == au.segment_id {
                                if write_video_frame_with_buf(tx, &au, &mut frame_scratch)
                                    .await
                                    .is_err()
                                {
                                    failed = true;
                                } else {
                                    maybe_send_fec(&conn_live_video, &au, fec_pct);
                                }
                            }
                        }
                        if failed {
                            cong_video.fetch_add(1, Ordering::Relaxed);
                            if let Some((_, mut bad)) = active_streams.remove(&w) {
                                let _ = bad.reset(VIDEO_RESET_STALE_SEGMENT.into());
                            }
                            awaiting_idr.insert(w, true);
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    cong_video.fetch_add(1, Ordering::Relaxed);
                    for (w, (_, mut bad)) in active_streams.drain() {
                        let _ = bad.reset(VIDEO_RESET_STALE_SEGMENT.into());
                        awaiting_idr.insert(w, true);
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
        for (_, (_, mut tx)) in active_streams.drain() {
            let _ = tx.finish();
        }
    });

    // 2.55 Trendline ABR + BBR3 实时码率与弱网 FEC 闭环控制（每 250ms 采样选中路径 RTT/丢包/带宽估算）
    let conn_abr = conn.clone();
    let state_abr = Arc::clone(&state);
    let cong_abr = Arc::clone(&congestion_events);
    let fec_abr = Arc::clone(&active_fec_pct);
    let user_max_bitrate_bps = Arc::new(AtomicU32::new(0));
    let abr_user_cap = Arc::clone(&user_max_bitrate_bps);
    let abr_task = tokio::spawn(async move {
        let mut abr = AbrController::default();
        let mut last_user_cap = 0u32;
        let mut ticker = tokio::time::interval(Duration::from_millis(250));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut prev_sent = 0u64;
        let mut prev_lost = 0u64;
        let mut prev_cong = 0u64;
        loop {
            ticker.tick().await;
            let cur_cap = abr_user_cap.load(Ordering::Relaxed);
            if cur_cap != last_user_cap {
                last_user_cap = cur_cap;
                let applied = abr.set_max_bitrate_bps(cur_cap);
                let hooks = state_abr.lock().await.hooks.clone();
                if let Some(h) = hooks {
                    h.on_bitrate_target(applied, abr.fec_redundancy_pct());
                }
            }
            let sample = {
                let paths = conn_abr.paths();
                paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next())
                    .map(|p| (p.is_relay(), p.stats()))
            };
            let Some((is_relay, st)) = sample else {
                continue;
            };
            let delta_sent = st.sent_packets.saturating_sub(prev_sent);
            let delta_lost = st.lost_packets.saturating_sub(prev_lost);
            let delta_quic_cong = st.congestion_events.saturating_sub(prev_cong) as u32;
            prev_sent = st.sent_packets;
            prev_lost = st.lost_packets;
            prev_cong = st.congestion_events;

            let app_cong = cong_abr.swap(0, Ordering::Relaxed);
            // 静止画面空闲感知：无发包且无拥塞事件时跳过本周期 ABR 评估，避免零流量期误判或码率震荡
            if delta_sent < 4 && app_cong == 0 && delta_quic_cong == 0 {
                continue;
            }
            let loss_ratio = if delta_sent >= 10 {
                (delta_lost as f32 / delta_sent as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };

            let decision = abr.observe(
                AbrObservation {
                    rtt_ms: st.rtt.as_secs_f64() * 1000.0,
                    congestion_events: delta_quic_cong.saturating_add(app_cong),
                    loss_ratio,
                    is_relay,
                    bbr_bandwidth_bps: st.bandwidth_estimate,
                },
                Instant::now(),
            );
            if decision.should_apply {
                fec_abr.store(decision.fec_redundancy_pct, Ordering::Relaxed);
                let hooks = state_abr.lock().await.hooks.clone();
                if let Some(h) = hooks {
                    h.on_bitrate_target(decision.target_bitrate_bps, decision.fec_redundancy_pct);
                }
            }
        }
    });

    // 2.6 独立 Host→Controller 单向事件推送流（光标形状、剪贴板更新），与主 RPC 控制流零冲突
    let conn_push = conn.clone();
    let push_perms = granted_permissions;
    let push_pump = tokio::spawn(async move {
        let mut push_stream: Option<iroh::endpoint::SendStream> = None;
        loop {
            match push_rx.recv().await {
                Ok(msg) => {
                    if matches!(msg, ControlMsg::ClipboardInline { .. })
                        && !push_perms.contains(PermissionMask::CLIPBOARD_READ)
                    {
                        continue;
                    }
                    if push_stream.is_none() {
                        let Ok(mut s) = conn_push.open_uni().await else {
                            break;
                        };
                        let _ = s.set_priority(STREAM_PRIORITY_CONTROL);
                        if write_stream_kind(&mut s, StreamKind::Control).await.is_err() {
                            break;
                        }
                        push_stream = Some(s);
                    }
                    if let Some(ref mut s) = push_stream {
                        if write_control_msg(s, &msg).await.is_err() {
                            break;
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    // 2.65 独立高优先级系统音频流推送任务（StreamKind::Audio = 0x05，权限门控 PermissionMask::AUDIO）
    let conn_audio = conn.clone();
    let audio_allowed = granted_permissions.contains(PermissionMask::AUDIO);
    let audio_pump = tokio::spawn(async move {
        if !audio_allowed {
            return;
        }
        let mut audio_stream: Option<iroh::endpoint::SendStream> = None;
        loop {
            match audio_rx.recv().await {
                Ok(pkt) => {
                    if audio_stream.is_none() {
                        let Ok(mut s) = conn_audio.open_uni().await else {
                            break;
                        };
                        let _ = s.set_priority(STREAM_PRIORITY_AUDIO);
                        if write_stream_kind(&mut s, StreamKind::Audio).await.is_err() {
                            break;
                        }
                        audio_stream = Some(s);
                    }
                    if let Some(ref mut s) = audio_stream {
                        if write_audio_packet(s, &pkt).await.is_err() {
                            audio_stream = None;
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
        if let Some(mut s) = audio_stream {
            let _ = s.finish();
        }
    });

    // 2.7 极速二进制输入接收通道 A：RFC 9221 QUIC 不可靠 Datagram（1000Hz 鼠标移动，零队头阻塞，丢弃乱序旧包）
    let conn_dg = conn.clone();
    let state_dg = Arc::clone(&state);
    let dg_input_task = tokio::spawn(async move {
        let mut last_seq = 0u64;
        while let Ok(bytes) = conn_dg.read_datagram().await {
            let Ok(pkt) = FastInputPacket::decode_bytes(&bytes) else {
                continue;
            };
            if pkt.input_seq <= last_seq {
                continue;
            }
            last_seq = pkt.input_seq;
            let hooks = {
                let mut guard = state_dg.lock().await;
                if guard
                    .authority
                    .validate_and_track_input(
                        &peer_id,
                        granted_permissions,
                        EpochStamp {
                            session_epoch: pkt.session_epoch,
                            window_epoch: pkt.window_epoch,
                            geometry_epoch: pkt.geometry_epoch,
                        },
                        &pkt.action,
                        Instant::now(),
                    )
                    .is_ok()
                {
                    guard.hooks.clone()
                } else {
                    None
                }
            };
            if let Some(h) = hooks {
                h.on_input(pkt.window_epoch, pkt.geometry_epoch, &pkt.action);
            }
        }
    });

    // 2.8 极速二进制输入与文件接收通道 B：分发 `StreamKind::Input` 与 `StreamKind::Bulk` 单向流
    let conn_uni_in = conn.clone();
    let state_uni_in = Arc::clone(&state);
    let uni_input_task = tokio::spawn(async move {
        while let Ok(mut uni) = conn_uni_in.accept_uni().await {
            let st = Arc::clone(&state_uni_in);
            let dl_dir = downloads_dir.clone();
            tokio::spawn(async move {
                let Ok(kind) = read_stream_kind(&mut uni).await else {
                    return;
                };
                match kind {
                    StreamKind::Input => {
                        while let Ok(Some(pkt)) = read_fast_input(&mut uni).await {
                            let hooks = {
                                let mut guard = st.lock().await;
                                if guard
                                    .authority
                                    .validate_and_track_input(
                                        &peer_id,
                                        granted_permissions,
                                        EpochStamp {
                                            session_epoch: pkt.session_epoch,
                                            window_epoch: pkt.window_epoch,
                                            geometry_epoch: pkt.geometry_epoch,
                                        },
                                        &pkt.action,
                                        Instant::now(),
                                    )
                                    .is_ok()
                                {
                                    guard.hooks.clone()
                                } else {
                                    None
                                }
                            };
                            if let Some(h) = hooks {
                                h.on_input(pkt.window_epoch, pkt.geometry_epoch, &pkt.action);
                            }
                        }
                    }
                    StreamKind::Bulk => {
                        if !granted_permissions.contains(PermissionMask::FILE_TRANSFER) {
                            warn!(%peer_id, "拒绝无 FILE_TRANSFER 权限的文件上传流");
                            return;
                        }
                        match receive_file_stream(&mut uni, &dl_dir).await {
                            Ok(info) => {
                                info!(%peer_id, file = %info.filename, bytes = info.total_bytes, "Host 已接收并校验远端文件");
                                let hooks = st.lock().await.hooks.clone();
                                if let Some(h) = hooks {
                                    h.on_file_received(&info);
                                }
                            }
                            Err(e) => {
                                warn!(%peer_id, "接收远端文件失败: {e}");
                            }
                        }
                    }
                    _ => {}
                }
            });
        }
    });

    // 3. 已授权会话主循环：Ping/Pong、窗口枚举/订阅、几何缩放、InputLease 与输入校验
    loop {
        let msg = match read_control_msg(&mut recv).await {
            Ok(m) => m,
            Err(_) => break,
        };

        match msg {
            ControlMsg::Ping { seq, sent_at_us } => {
                write_control_msg(
                    &mut send,
                    &ControlMsg::Pong {
                        seq,
                        echo_sent_at_us: sent_at_us,
                    },
                )
                .await?;
            }
            ControlMsg::AcquireInputLease {
                session_epoch: req_epoch,
                ttl_ms,
            } => {
                let mut guard = state.lock().await;
                let ttl = Duration::from_millis(ttl_ms.clamp(500, 30_000));
                match guard.authority.acquire_input_lease(
                    peer_id,
                    granted_permissions,
                    req_epoch,
                    ttl,
                    Instant::now(),
                ) {
                    Ok(lease) => {
                        write_control_msg(
                            &mut send,
                            &ControlMsg::InputLeaseAck {
                                granted: true,
                                lease_id: Some(lease.lease_id),
                                reason: None,
                            },
                        )
                        .await?;
                    }
                    Err(e) => {
                        write_control_msg(
                            &mut send,
                            &ControlMsg::InputLeaseAck {
                                granted: false,
                                lease_id: None,
                                reason: Some(e.to_string()),
                            },
                        )
                        .await?;
                    }
                }
            }
            ControlMsg::InputEvent {
                session_epoch: req_epoch,
                window_epoch,
                geometry_epoch,
                input_seq,
                kind,
            } => {
                let mut guard = state.lock().await;
                let res = guard.authority.validate_and_track_input(
                    &peer_id,
                    granted_permissions,
                    EpochStamp {
                        session_epoch: req_epoch,
                        window_epoch,
                        geometry_epoch,
                    },
                    &kind,
                    Instant::now(),
                );
                let (accepted, reason) = match res {
                    Ok(()) => {
                        if let Some(hooks) = guard.hooks.clone() {
                            drop(guard);
                            hooks.on_input(window_epoch, geometry_epoch, &kind);
                        }
                        (true, None)
                    }
                    Err(e) => (false, Some(e.to_string())),
                };
                write_control_msg(
                    &mut send,
                    &ControlMsg::InputAck {
                        input_seq,
                        accepted,
                        reason,
                    },
                )
                .await?;
            }
            ControlMsg::ListWindows => {
                let windows = {
                    let guard = state.lock().await;
                    guard.windows.clone()
                };
                write_control_msg(&mut send, &ControlMsg::WindowListSnapshot { windows }).await?;
            }
            ControlMsg::SubscribeTarget {
                scope,
                preferred_codec,
            } => {
                let mut effective_client = client_caps.clone();
                if let Some(VideoCodec::H264_8Bit) = preferred_codec {
                    effective_client.hevc_8bit_main = false;
                    effective_client.hevc_10bit_main10 = false;
                }
                match negotiate_video_profile(&host_caps, &effective_client) {
                    Ok(profile) => {
                        let w_epoch = scope_to_window_epoch(scope);
                        let g_epoch = 1u64;
                        let hooks = {
                            let mut guard = state.lock().await;
                            guard.authority.register_subscribed_window(w_epoch, g_epoch);
                            guard.hooks.clone()
                        };
                        session_active_streams.fetch_add(1, Ordering::Relaxed);
                        if let Some(h) = hooks {
                            h.on_subscribe(w_epoch, scope, &profile);
                        }
                        write_control_msg(
                            &mut send,
                            &ControlMsg::SubscribeAck {
                                accepted: true,
                                window_epoch: w_epoch,
                                geometry_epoch: g_epoch,
                                negotiated: Some(profile),
                                reason: None,
                            },
                        )
                        .await?;
                    }
                    Err(e) => {
                        write_control_msg(
                            &mut send,
                            &ControlMsg::SubscribeAck {
                                accepted: false,
                                window_epoch: 0,
                                geometry_epoch: 0,
                                negotiated: None,
                                reason: Some(e.to_string()),
                            },
                        )
                        .await?;
                    }
                }
            }
            ControlMsg::UnsubscribeTarget { window_epoch } => {
                let hooks = {
                    let mut guard = state.lock().await;
                    guard.authority.unregister_subscribed_window(window_epoch);
                    guard.hooks.clone()
                };
                let _ = session_active_streams.fetch_update(
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                    |v| Some(v.saturating_sub(1)),
                );
                if let Some(h) = hooks {
                    h.on_unsubscribe(window_epoch);
                }
                write_control_msg(&mut send, &ControlMsg::UnsubscribeAck { window_epoch }).await?;
            }
            ControlMsg::ClipboardInline { text_utf8, .. } => {
                if granted_permissions.contains(PermissionMask::CLIPBOARD_WRITE) {
                    let hooks = state.lock().await.hooks.clone();
                    if let Some(h) = hooks {
                        h.on_clipboard_text(&text_utf8);
                    }
                }
            }
            ControlMsg::RequestResize {
                request_id,
                window_epoch,
                logical_width,
                logical_height,
            } => {
                if !granted_permissions.contains(PermissionMask::WINDOW_MANAGE) {
                    write_control_msg(
                        &mut send,
                        &ControlMsg::Error {
                            message: "当前会话无 WINDOW_MANAGE 权限".into(),
                        },
                    )
                    .await?;
                } else {
                    let (g_epoch, hooks) = {
                        let guard = state.lock().await;
                        (guard.authority.active_geometry_epoch(), guard.hooks.clone())
                    };
                    if let Some(h) = hooks {
                        h.on_resize(window_epoch, logical_width, logical_height);
                    }
                    let ack = WindowGeometryAck {
                        request_id,
                        window_epoch,
                        geometry_epoch: g_epoch,
                        logical_origin_x: 0,
                        logical_origin_y: 0,
                        actual_logical_width: logical_width,
                        actual_logical_height: logical_height,
                        actual_pixel_width: (logical_width.min(u16::MAX as u32)) as u16,
                        actual_pixel_height: (logical_height.min(u16::MAX as u32)) as u16,
                        content_insets: ContentInsets::default(),
                    };
                    write_control_msg(&mut send, &ControlMsg::GeometryAck(ack)).await?;
                }
            }
            ControlMsg::GetDisplayScale { display_index } => {
                let hooks = state.lock().await.hooks.clone();
                let info = hooks
                    .map(|h| h.on_get_display_scale(display_index))
                    .unwrap_or(DisplayScaleInfo {
                        display_index,
                        supported: false,
                        ..Default::default()
                    });
                write_control_msg(&mut send, &ControlMsg::DisplayScaleSnapshot(info)).await?;
            }
            ControlMsg::SetDisplayScale {
                display_index,
                scale_pct,
            } => {
                if !granted_permissions.contains(PermissionMask::WINDOW_MANAGE) {
                    let hooks = state.lock().await.hooks.clone();
                    let cur = hooks
                        .map(|h| h.on_get_display_scale(display_index))
                        .unwrap_or(DisplayScaleInfo {
                            display_index,
                            supported: false,
                            ..Default::default()
                        });
                    write_control_msg(
                        &mut send,
                        &ControlMsg::DisplayScaleAck {
                            accepted: false,
                            info: cur,
                            reason: Some("当前会话无 WINDOW_MANAGE 权限（仅查看模式）".into()),
                        },
                    )
                    .await?;
                } else {
                    let hooks = state.lock().await.hooks.clone();
                    let (accepted, info, reason) = match hooks {
                        Some(h) => match h.on_set_display_scale(display_index, scale_pct) {
                            Ok(info) => (true, info, None),
                            Err(e) => {
                                let cur = h.on_get_display_scale(display_index);
                                (false, cur, Some(e.to_string()))
                            }
                        },
                        None => (
                            false,
                            DisplayScaleInfo {
                                display_index,
                                supported: false,
                                ..Default::default()
                            },
                            Some("当前 Host 未启用显示缩放回调".into()),
                        ),
                    };
                    write_control_msg(
                        &mut send,
                        &ControlMsg::DisplayScaleAck {
                            accepted,
                            info,
                            reason,
                        },
                    )
                    .await?;
                }
            }
            ControlMsg::GetDisplayModes { display_index } => {
                let hooks = state.lock().await.hooks.clone();
                let info = hooks
                    .map(|h| h.on_get_display_modes(display_index))
                    .unwrap_or(DisplayModesInfo {
                        display_index,
                        supported: false,
                        ..Default::default()
                    });
                write_control_msg(&mut send, &ControlMsg::DisplayModesSnapshot(info)).await?;
            }
            ControlMsg::SetDisplayMode {
                display_index,
                width,
                height,
                refresh_hz,
                restore_on_disconnect,
            } => {
                if !granted_permissions.contains(PermissionMask::WINDOW_MANAGE) {
                    let hooks = state.lock().await.hooks.clone();
                    let cur = hooks
                        .map(|h| h.on_get_display_modes(display_index))
                        .unwrap_or(DisplayModesInfo {
                            display_index,
                            supported: false,
                            ..Default::default()
                        });
                    write_control_msg(
                        &mut send,
                        &ControlMsg::DisplayModeAck {
                            accepted: false,
                            info: cur,
                            reason: Some("当前会话无 WINDOW_MANAGE 权限（仅查看模式）".into()),
                        },
                    )
                    .await?;
                } else {
                    let hooks = state.lock().await.hooks.clone();
                    let (accepted, info, reason) = match hooks {
                        Some(h) => match h.on_set_display_mode(
                            display_index,
                            width,
                            height,
                            refresh_hz,
                            restore_on_disconnect,
                        ) {
                            Ok(info) => (true, info, None),
                            Err(e) => {
                                let cur = h.on_get_display_modes(display_index);
                                (false, cur, Some(e.to_string()))
                            }
                        },
                        None => (
                            false,
                            DisplayModesInfo {
                                display_index,
                                supported: false,
                                ..Default::default()
                            },
                            Some("当前 Host 未启用分辨率切换回调".into()),
                        ),
                    };
                    write_control_msg(
                        &mut send,
                        &ControlMsg::DisplayModeAck {
                            accepted,
                            info,
                            reason,
                        },
                    )
                    .await?;
                }
            }
            ControlMsg::SetStreamPreferences(prefs) => {
                let clamped = StreamPreferences {
                    max_fps: if prefs.max_fps == 0 {
                        60
                    } else {
                        prefs.max_fps.clamp(15, 120)
                    },
                    max_bitrate_mbps: prefs.max_bitrate_mbps.min(80),
                    show_remote_cursor: prefs.show_remote_cursor,
                };
                user_max_bitrate_bps.store(
                    clamped.max_bitrate_mbps.saturating_mul(1_000_000),
                    Ordering::Relaxed,
                );
                let hooks = state.lock().await.hooks.clone();
                if let Some(h) = hooks {
                    h.on_set_stream_preferences(clamped);
                    if clamped.max_bitrate_mbps > 0 {
                        h.on_bitrate_target(
                            clamped.max_bitrate_mbps * 1_000_000,
                            active_fec_pct.load(Ordering::Relaxed),
                        );
                    }
                }
                write_control_msg(
                    &mut send,
                    &ControlMsg::StreamPreferencesAck {
                        accepted: true,
                        applied: clamped,
                    },
                )
                .await?;
            }
            ControlMsg::RequestKeyFrame {
                window_epoch,
                due_to_congestion,
            } => {
                let hooks = state.lock().await.hooks.clone();
                if let Some(h) = hooks {
                    h.on_keyframe_requested(window_epoch, due_to_congestion);
                }
            }
            ControlMsg::StartVideoBench {
                window_count,
                segments_per_window,
                frames_per_segment,
                frame_payload_bytes,
                inject_stale_reset,
            } => {
                let win_n = window_count.clamp(1, 4);
                let seg_n = segments_per_window.clamp(1, 50);
                let frm_n = frames_per_segment.clamp(1, 120);
                let payload_len = (frame_payload_bytes as usize).clamp(256, 512 * 1024);
                let total = (win_n as u32) * seg_n;

                write_control_msg(
                    &mut send,
                    &ControlMsg::VideoBenchAck {
                        accepted: true,
                        total_segments_planned: total,
                    },
                )
                .await?;

                // 后台并发推送各窗口闭合 GOP 单向流，确保 Control 循环持续低延迟响应 Ping 与输入！
                let conn_video = conn.clone();
                tokio::spawn(async move {
                    let mut handles = Vec::new();
                    for w in 1..=(win_n as u64) {
                        let c = conn_video.clone();
                        handles.push(tokio::spawn(async move {
                            let mut frame_seq = 1u64;
                            for seg_idx in 1..=(seg_n as u64) {
                                let header = VideoSegmentHeader {
                                    window_epoch: w,
                                    segment_id: seg_idx,
                                    codec: VideoCodec::H264_8Bit,
                                    codec_config_gen: 1,
                                    coded_width: 1920,
                                    coded_height: 1088,
                                    visible_width: 1920,
                                    visible_height: 1080,
                                };
                                let mut frames = Vec::with_capacity(frm_n as usize);
                                for idx in 0..frm_n {
                                    let kind = if idx == 0 {
                                        FrameKind::IdrWithConfig
                                    } else {
                                        FrameKind::Predicted
                                    };
                                    let sz = if idx == 0 {
                                        payload_len * 2
                                    } else {
                                        payload_len
                                    };
                                    frames.push(EncodedAccessUnit {
                                        window_epoch: w,
                                        geometry_epoch: 1,
                                        codec_config_gen: 1,
                                        segment_id: seg_idx,
                                        frame_seq,
                                        pts_us: frame_seq * 16_666,
                                        codec: VideoCodec::H264_8Bit,
                                        kind,
                                        coded_width: 1920,
                                        coded_height: 1088,
                                        visible_width: 1920,
                                        visible_height: 1080,
                                        payload: Bytes::from(vec![(w as u8) ^ (idx as u8); sz]),
                                    });
                                    frame_seq += 1;
                                }
                                // 模拟第 1 个窗口的第 1 个分段中途因滞留触发 RESET_STREAM，由第 2 个分段 IDR 干净接管
                                let abort_after = if inject_stale_reset && w == 1 && seg_idx == 1 && frm_n >= 3 {
                                    Some(2)
                                } else {
                                    None
                                };
                                let _ = send_closed_gop_segment(&c, &header, &frames, abort_after).await;
                            }
                        }));
                    }
                    for h in handles {
                        let _ = h.await;
                    }
                });
            }
            other => {
                warn!(%peer_id, ?other, "收到暂未处理的控制消息");
            }
        }
    }

    // 4. 断开连接立即停止视频/ABR/推送/音频/快速输入泵、清理租约并 100% 释放本会话全部按下按键
    video_pump.abort();
    abr_task.abort();
    push_pump.abort();
    audio_pump.abort();
    dg_input_task.abort();
    uni_input_task.abort();
    let (released, hooks) = {
        let mut guard = state.lock().await;
        guard.active_sessions.remove(&live_session_id);
        (guard.authority.revoke_active_lease(), guard.hooks.clone())
    };
    if let Some(h) = hooks {
        if !released.is_empty() {
            h.on_release_keys(&released);
            info!(%peer_id, ?released, "会话结束已自动释放残留按键");
        }
        h.on_session_disconnected();
    }
    Ok(())
}

struct TelemetryWindow {
    ts: Instant,
    rx_bytes: u64,
    tx_bytes: u64,
    sent_pkts: u64,
    lost_pkts: u64,
    last_rx_bps: u64,
    last_tx_bps: u64,
    last_loss_pct: f32,
}

/// 已认证的控制端会话句柄。
pub struct ControllerSession {
    pub conn: Connection,
    pub session_epoch: u64,
    pub granted_permissions: PermissionMask,
    send: iroh::endpoint::SendStream,
    recv: iroh::endpoint::RecvStream,
    telemetry_prev: std::sync::Mutex<TelemetryWindow>,
}

impl ControllerSession {
    /// 通过一次性配对票据连接 Host（严格按本地网络策略过滤候选，票据不可放宽策略）。
    pub async fn connect_with_ticket(
        endpoint: &NnEndpoint,
        ticket: &PairingTicket,
        client_label: impl Into<String>,
        requested_permissions: PermissionMask,
    ) -> Result<Self> {
        let host_id = ticket.host_endpoint_id()?;
        let mut raw_addr = EndpointAddr::new(host_id);
        for sock in &ticket.direct_addrs {
            raw_addr = raw_addr.with_ip_addr(*sock);
        }
        for url in &ticket.relay_urls {
            if let Ok(parsed) = url.parse() {
                raw_addr = raw_addr.with_relay_url(parsed);
            }
        }
        let filtered = endpoint.policy().filter_endpoint_addr(&raw_addr)?;

        let conn = endpoint
            .endpoint()
            .connect(filtered, ALPN)
            .await
            .map_err(|e| NnError::Transport(format!("QUIC 连接 Host 失败: {e}")))?;

        if conn.remote_id() != host_id {
            conn.close(1u32.into(), b"peer_id_mismatch");
            return Err(NnError::Unauthorized(
                "对端 TLS EndpointId 与票据不匹配".into(),
            ));
        }

        let tls_exporter = NnEndpoint::export_channel_binding(&conn)?;
        let proof = compute_channel_binding_proof(
            &tls_exporter,
            &host_id,
            &endpoint.id(),
            &ticket.one_time_secret,
        );
        Self::handshake(
            conn,
            client_label.into(),
            AuthMode::PairingTicket {
                ticket_id: ticket.ticket_id,
                channel_binding_proof: proof,
            },
            requested_permissions,
        )
        .await
    }

    /// 通过持久化 `EndpointId` 重连已配对 Host（无需 9 位码或新票据）。
    pub async fn connect_persisted(
        endpoint: &NnEndpoint,
        target: &EndpointAddr,
        client_label: impl Into<String>,
        requested_permissions: PermissionMask,
    ) -> Result<Self> {
        let filtered = endpoint.policy().filter_endpoint_addr(target)?;
        let expected_id = filtered.id;

        let conn = endpoint
            .endpoint()
            .connect(filtered, ALPN)
            .await
            .map_err(|e| NnError::Transport(format!("重连 Host 失败: {e}")))?;

        if conn.remote_id() != expected_id {
            conn.close(1u32.into(), b"peer_id_mismatch");
            return Err(NnError::Unauthorized("重连对端 EndpointId 不匹配".into()));
        }

        let tls_exporter = NnEndpoint::export_channel_binding(&conn)?;
        let proof = compute_reconnect_binding_proof(&tls_exporter, &expected_id, &endpoint.id());
        Self::handshake(
            conn,
            client_label.into(),
            AuthMode::PersistedTrust {
                channel_binding_proof: proof,
            },
            requested_permissions,
        )
        .await
    }

    async fn handshake(
        conn: Connection,
        client_label: String,
        mode: AuthMode,
        requested_permissions: PermissionMask,
    ) -> Result<Self> {
        let (mut send, mut recv) = conn
            .open_bi()
            .await
            .map_err(|e| NnError::Transport(format!("open_bi 失败: {e}")))?;
        let _ = send.set_priority(STREAM_PRIORITY_CONTROL);

        // 流水线单 RTT 认证握手：将 Hello 与 AuthRequest 在同一次飞行内连续发出，
        // 建连鉴权往返直接减半（2 RTT -> 1 RTT），同时完全兼容 Host 顺序解包。
        write_stream_kind(&mut send, StreamKind::Control).await?;
        write_control_msg(
            &mut send,
            &ControlMsg::Hello {
                major: PROTOCOL_MAJOR,
                minor: PROTOCOL_MINOR,
                client_label,
                max_control_bytes: MAX_CONTROL_FRAME_BYTES as u32,
                capabilities: CodecCapabilities::default(),
            },
        )
        .await?;
        write_control_msg(
            &mut send,
            &ControlMsg::AuthRequest {
                mode,
                requested_permissions,
            },
        )
        .await?;

        let session_epoch = match read_control_msg(&mut recv).await? {
            ControlMsg::HelloAck { session_epoch, .. } => session_epoch,
            ControlMsg::Error { message } => return Err(NnError::Protocol(message)),
            other => return Err(NnError::Protocol(format!("期望 HelloAck，收到 {other:?}"))),
        };

        let granted_permissions = match read_control_msg(&mut recv).await? {
            ControlMsg::AuthResponse {
                accepted: true,
                granted_permissions,
                ..
            } => granted_permissions,
            ControlMsg::AuthResponse {
                accepted: false,
                reason,
                ..
            } => {
                conn.close(2u32.into(), b"auth_rejected");
                return Err(NnError::Unauthorized(
                    reason.unwrap_or_else(|| "Host 拒绝认证".into()),
                ));
            }
            other => {
                return Err(NnError::Protocol(format!(
                    "期望 AuthResponse，收到 {other:?}"
                )));
            }
        };

        let init_st = conn.stats();
        Ok(Self {
            conn,
            session_epoch,
            granted_permissions,
            send,
            recv,
            telemetry_prev: std::sync::Mutex::new(TelemetryWindow {
                ts: Instant::now(),
                rx_bytes: init_st.udp_rx.bytes,
                tx_bytes: init_st.udp_tx.bytes,
                sent_pkts: init_st.sent_packets,
                lost_pkts: init_st.lost_packets,
                last_rx_bps: 0,
                last_tx_bps: 0,
                last_loss_pct: 0.0,
            }),
        })
    }

    pub async fn ping(&mut self, seq: u64) -> Result<Duration> {
        let start = Instant::now();
        write_control_msg(
            &mut self.send,
            &ControlMsg::Ping {
                seq,
                sent_at_us: seq,
            },
        )
        .await?;
        match read_control_msg(&mut self.recv).await? {
            ControlMsg::Pong {
                seq: got,
                echo_sent_at_us: _,
            } if got == seq => Ok(start.elapsed()),
            other => Err(NnError::Protocol(format!("Ping 收到意外响应: {other:?}"))),
        }
    }

    pub async fn acquire_input_lease(&mut self, ttl_ms: u64) -> Result<u64> {
        write_control_msg(
            &mut self.send,
            &ControlMsg::AcquireInputLease {
                session_epoch: self.session_epoch,
                ttl_ms,
            },
        )
        .await?;
        match read_control_msg(&mut self.recv).await? {
            ControlMsg::InputLeaseAck {
                granted: true,
                lease_id: Some(id),
                ..
            } => Ok(id),
            ControlMsg::InputLeaseAck {
                granted: false,
                reason,
                ..
            } => Err(NnError::LeaseRejected(
                reason.unwrap_or_else(|| "获取输入租约被拒绝".into()),
            )),
            other => Err(NnError::Protocol(format!("期望 InputLeaseAck，收到 {other:?}"))),
        }
    }

    pub async fn send_input(
        &mut self,
        session_epoch: u64,
        window_epoch: u64,
        geometry_epoch: u64,
        input_seq: u64,
        kind: InputAction,
    ) -> Result<()> {
        write_control_msg(
            &mut self.send,
            &ControlMsg::InputEvent {
                session_epoch,
                window_epoch,
                geometry_epoch,
                input_seq,
                kind,
            },
        )
        .await?;
        match read_control_msg(&mut self.recv).await? {
            ControlMsg::InputAck { accepted: true, .. } => Ok(()),
            ControlMsg::InputAck {
                accepted: false,
                reason,
                ..
            } => Err(NnError::LeaseRejected(
                reason.unwrap_or_else(|| "输入事件被拒绝".into()),
            )),
            other => Err(NnError::Protocol(format!("期望 InputAck，收到 {other:?}"))),
        }
    }

    pub async fn list_windows(&mut self) -> Result<Vec<WindowNode>> {
        write_control_msg(&mut self.send, &ControlMsg::ListWindows).await?;
        match read_control_msg(&mut self.recv).await? {
            ControlMsg::WindowListSnapshot { windows } => Ok(windows),
            other => Err(NnError::Protocol(format!(
                "期望 WindowListSnapshot，收到 {other:?}"
            ))),
        }
    }

    pub async fn subscribe_target(
        &mut self,
        scope: ShareScope,
        preferred_codec: Option<VideoCodec>,
    ) -> Result<(u64, u64, NegotiatedVideoProfile)> {
        write_control_msg(
            &mut self.send,
            &ControlMsg::SubscribeTarget {
                scope,
                preferred_codec,
            },
        )
        .await?;
        match read_control_msg(&mut self.recv).await? {
            ControlMsg::SubscribeAck {
                accepted: true,
                window_epoch,
                geometry_epoch,
                negotiated: Some(profile),
                ..
            } => Ok((window_epoch, geometry_epoch, profile)),
            ControlMsg::SubscribeAck {
                accepted: false,
                reason,
                ..
            } => Err(NnError::Protocol(
                reason.unwrap_or_else(|| "订阅目标被拒绝".into()),
            )),
            other => Err(NnError::Protocol(format!(
                "期望 SubscribeAck，收到 {other:?}"
            ))),
        }
    }

    pub async fn unsubscribe_target(&mut self, window_epoch: u64) -> Result<()> {
        write_control_msg(&mut self.send, &ControlMsg::UnsubscribeTarget { window_epoch }).await?;
        match read_control_msg(&mut self.recv).await? {
            ControlMsg::UnsubscribeAck { .. } => Ok(()),
            other => Err(NnError::Protocol(format!(
                "期望 UnsubscribeAck，收到 {other:?}"
            ))),
        }
    }

    pub async fn send_clipboard_text(&mut self, text_utf8: String) -> Result<()> {
        let content_sha256 = *blake3::hash(text_utf8.as_bytes()).as_bytes();
        write_control_msg(
            &mut self.send,
            &ControlMsg::ClipboardInline {
                mime: "text/plain".into(),
                content_sha256,
                text_utf8,
            },
        )
        .await
    }

    /// 经低优先级 `StreamKind::Bulk` QUIC 单向流发送本地文件（含 BLAKE3 完整性校验，不阻塞实时音视频）。
    pub async fn send_file(
        &self,
        source_path: &std::path::Path,
        on_progress: impl Fn(u64, u64),
    ) -> Result<FileTransferHeader> {
        send_file_on_connection(&self.conn, source_path, on_progress).await
    }

    /// 非阻塞检测底层 QUIC 连接是否仍然存活（供客户端自动重连心跳使用）。
    pub fn is_alive(&self) -> bool {
        self.conn.close_reason().is_none()
    }

    pub async fn request_resize(
        &mut self,
        request_id: u64,
        window_epoch: u64,
        logical_width: u32,
        logical_height: u32,
    ) -> Result<WindowGeometryAck> {
        write_control_msg(
            &mut self.send,
            &ControlMsg::RequestResize {
                request_id,
                window_epoch,
                logical_width,
                logical_height,
            },
        )
        .await?;
        match read_control_msg(&mut self.recv).await? {
            ControlMsg::GeometryAck(ack) => Ok(ack),
            ControlMsg::Error { message } => Err(NnError::Unauthorized(message)),
            other => Err(NnError::Protocol(format!(
                "期望 GeometryAck，收到 {other:?}"
            ))),
        }
    }

    pub async fn get_display_scale(&mut self, display_index: u32) -> Result<DisplayScaleInfo> {
        write_control_msg(
            &mut self.send,
            &ControlMsg::GetDisplayScale { display_index },
        )
        .await?;
        match read_control_msg(&mut self.recv).await? {
            ControlMsg::DisplayScaleSnapshot(info) => Ok(info),
            ControlMsg::Error { message } => Err(NnError::Protocol(message)),
            other => Err(NnError::Protocol(format!(
                "期望 DisplayScaleSnapshot，收到 {other:?}"
            ))),
        }
    }

    pub async fn set_display_scale(
        &mut self,
        display_index: u32,
        scale_pct: u32,
    ) -> Result<DisplayScaleInfo> {
        write_control_msg(
            &mut self.send,
            &ControlMsg::SetDisplayScale {
                display_index,
                scale_pct,
            },
        )
        .await?;
        match read_control_msg(&mut self.recv).await? {
            ControlMsg::DisplayScaleAck {
                accepted: true,
                info,
                ..
            } => Ok(info),
            ControlMsg::DisplayScaleAck {
                accepted: false,
                reason,
                ..
            } => Err(NnError::Unauthorized(
                reason.unwrap_or_else(|| "切换远端显示器缩放失败".into()),
            )),
            ControlMsg::Error { message } => Err(NnError::Unauthorized(message)),
            other => Err(NnError::Protocol(format!(
                "期望 DisplayScaleAck，收到 {other:?}"
            ))),
        }
    }

    pub async fn get_display_modes(&mut self, display_index: u32) -> Result<DisplayModesInfo> {
        write_control_msg(
            &mut self.send,
            &ControlMsg::GetDisplayModes { display_index },
        )
        .await?;
        match read_control_msg(&mut self.recv).await? {
            ControlMsg::DisplayModesSnapshot(info) => Ok(info),
            ControlMsg::Error { message } => Err(NnError::Protocol(message)),
            other => Err(NnError::Protocol(format!(
                "期望 DisplayModesSnapshot，收到 {other:?}"
            ))),
        }
    }

    pub async fn set_display_mode(
        &mut self,
        display_index: u32,
        width: u32,
        height: u32,
        refresh_hz: u32,
        restore_on_disconnect: bool,
    ) -> Result<DisplayModesInfo> {
        write_control_msg(
            &mut self.send,
            &ControlMsg::SetDisplayMode {
                display_index,
                width,
                height,
                refresh_hz,
                restore_on_disconnect,
            },
        )
        .await?;
        match read_control_msg(&mut self.recv).await? {
            ControlMsg::DisplayModeAck {
                accepted: true,
                info,
                ..
            } => Ok(info),
            ControlMsg::DisplayModeAck {
                accepted: false,
                reason,
                ..
            } => Err(NnError::Unauthorized(
                reason.unwrap_or_else(|| "切换远端显示器分辨率失败".into()),
            )),
            ControlMsg::Error { message } => Err(NnError::Unauthorized(message)),
            other => Err(NnError::Protocol(format!(
                "期望 DisplayModeAck，收到 {other:?}"
            ))),
        }
    }

    pub async fn set_stream_preferences(
        &mut self,
        prefs: StreamPreferences,
    ) -> Result<StreamPreferences> {
        write_control_msg(&mut self.send, &ControlMsg::SetStreamPreferences(prefs)).await?;
        match read_control_msg(&mut self.recv).await? {
            ControlMsg::StreamPreferencesAck { applied, .. } => Ok(applied),
            ControlMsg::Error { message } => Err(NnError::Protocol(message)),
            other => Err(NnError::Protocol(format!(
                "期望 StreamPreferencesAck，收到 {other:?}"
            ))),
        }
    }

    pub async fn request_keyframe(
        &mut self,
        window_epoch: u64,
        due_to_congestion: bool,
    ) -> Result<()> {
        write_control_msg(
            &mut self.send,
            &ControlMsg::RequestKeyFrame {
                window_epoch,
                due_to_congestion,
            },
        )
        .await
    }

    pub async fn start_video_bench(
        &mut self,
        window_count: u8,
        segments_per_window: u32,
        frames_per_segment: u32,
        frame_payload_bytes: u32,
        inject_stale_reset: bool,
    ) -> Result<u32> {
        write_control_msg(
            &mut self.send,
            &ControlMsg::StartVideoBench {
                window_count,
                segments_per_window,
                frames_per_segment,
                frame_payload_bytes,
                inject_stale_reset,
            },
        )
        .await?;
        match read_control_msg(&mut self.recv).await? {
            ControlMsg::VideoBenchAck {
                accepted: true,
                total_segments_planned,
            } => Ok(total_segments_planned),
            other => Err(NnError::Protocol(format!(
                "期望 VideoBenchAck，收到 {other:?}"
            ))),
        }
    }

    pub fn paths(&self) -> Vec<PathSnapshot> {
        NnEndpoint::inspect_paths(&self.conn)
    }

    /// 采集主控端实时网络与吞吐遥测（下行/上行瞬时网速 bps、RTT、丢包率、BBR3 估算带宽与拥塞窗口）。
    pub fn telemetry_snapshot(&self) -> SessionTelemetry {
        let now = Instant::now();
        let st = self.conn.stats();
        let rx_bytes = st.udp_rx.bytes;
        let tx_bytes = st.udp_tx.bytes;
        let sent_pkts = st.sent_packets;
        let lost_pkts = st.lost_packets;

        let (rx_bps, tx_bps, loss_pct) = {
            let mut g = self
                .telemetry_prev
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let dt = now.saturating_duration_since(g.ts).as_secs_f64();
            if dt >= 0.25 {
                let d_rx = rx_bytes.saturating_sub(g.rx_bytes);
                let d_tx = tx_bytes.saturating_sub(g.tx_bytes);
                let d_sent = sent_pkts.saturating_sub(g.sent_pkts);
                let d_lost = lost_pkts.saturating_sub(g.lost_pkts);
                let r_bps = ((d_rx as f64) * 8.0 / dt) as u64;
                let t_bps = ((d_tx as f64) * 8.0 / dt) as u64;
                let l_pct = if d_sent >= 5 {
                    ((d_lost as f32) * 100.0 / (d_sent as f32)).clamp(0.0, 100.0)
                } else {
                    0.0
                };
                *g = TelemetryWindow {
                    ts: now,
                    rx_bytes,
                    tx_bytes,
                    sent_pkts,
                    lost_pkts,
                    last_rx_bps: r_bps,
                    last_tx_bps: t_bps,
                    last_loss_pct: l_pct,
                };
                (r_bps, t_bps, l_pct)
            } else {
                (g.last_rx_bps, g.last_tx_bps, g.last_loss_pct)
            }
        };

        let paths = self.conn.paths();
        let sel = paths.iter().find(|p| p.is_selected()).or_else(|| paths.iter().next());
        let (is_relay, remote_addr, rtt_ms, bbr_bandwidth_bps, cwnd_bytes) = sel
            .map(|p| {
                let ps = p.stats();
                (
                    p.is_relay(),
                    p.remote_addr().to_string(),
                    ps.rtt.as_secs_f64() * 1000.0,
                    ps.bandwidth_estimate,
                    ps.cwnd,
                )
            })
            .unwrap_or_else(|| (false, String::new(), 0.0, None, 0));

        SessionTelemetry {
            is_relay,
            remote_addr,
            rtt_ms,
            rx_bps,
            tx_bps,
            rx_bytes_total: rx_bytes,
            tx_bytes_total: tx_bytes,
            loss_pct,
            bbr_bandwidth_bps,
            cwnd_bytes,
            fec_recovered_frames: 0,
        }
    }

    /// 创建无锁非阻塞极速输入发送器（独立于 RPC 控制流互斥锁，零 RTT 阻塞）：
    /// - `MouseMove` 同步走 QUIC RFC 9221 不可靠 Datagram（~2µs 返回，零队头阻塞）；
    /// - 点击/键盘/滚轮/IME 非阻塞投递到最高优先级（120）`StreamKind::Input` 单向流。
    pub fn create_fast_input_sender(&self) -> FastInputSender {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<FastInputPacket>();
        let conn_writer = self.conn.clone();
        let writer_task = tokio::spawn(async move {
            let mut stream: Option<iroh::endpoint::SendStream> = None;
            while let Some(pkt) = rx.recv().await {
                if stream.is_none() {
                    let Ok(mut s) = conn_writer.open_uni().await else {
                        break;
                    };
                    let _ = s.set_priority(STREAM_PRIORITY_INPUT);
                    if write_stream_kind(&mut s, StreamKind::Input).await.is_err() {
                        break;
                    }
                    stream = Some(s);
                }
                if let Some(ref mut s) = stream {
                    if write_fast_input(s, &pkt).await.is_err() {
                        stream = None;
                    }
                }
            }
        });
        FastInputSender {
            conn: self.conn.clone(),
            session_epoch: self.session_epoch,
            reliable_tx: tx,
            _writer_guard: Arc::new(AbortOnDrop(writer_task)),
        }
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// 经低优先级 `StreamKind::Bulk` QUIC 单向流发送本地文件（供 Controller→Host 或 Host→Controller 复用）。
pub async fn send_file_on_connection(
    conn: &Connection,
    source_path: &std::path::Path,
    on_progress: impl Fn(u64, u64),
) -> Result<FileTransferHeader> {
    let mut tx = conn
        .open_uni()
        .await
        .map_err(|e| NnError::Transport(format!("打开 Bulk 文件流失败: {e}")))?;
    let _ = tx.set_priority(STREAM_PRIORITY_BULK);
    let hdr = send_file_stream(&mut tx, source_path, on_progress).await?;
    let _ = tx.finish();
    Ok(hdr)
}

/// 无锁非阻塞极速输入发送句柄（可跨线程 `Clone`，适合从 AppKit/UIKit/Win32 UI 主线程直接调用，微秒级返回）。
#[derive(Clone)]
pub struct FastInputSender {
    conn: Connection,
    session_epoch: u64,
    reliable_tx: tokio::sync::mpsc::UnboundedSender<FastInputPacket>,
    _writer_guard: Arc<AbortOnDrop>,
}

impl FastInputSender {
    pub fn send_fast(
        &self,
        window_epoch: u64,
        geometry_epoch: u64,
        input_seq: u64,
        action: InputAction,
    ) -> bool {
        let pkt = FastInputPacket {
            session_epoch: self.session_epoch,
            window_epoch,
            geometry_epoch,
            input_seq,
            action,
        };
        // 鼠标移动优先走 QUIC Datagram（零流锁、零队头阻塞）；若对端/MTU 暂不支持则自动降级可靠输入流
        if matches!(pkt.action, InputAction::MouseMove { .. }) {
            if let Ok((hdr, None)) = pkt.encode_header() {
                if self.conn.send_datagram(Bytes::copy_from_slice(&hdr)).is_ok() {
                    return true;
                }
            }
        }
        self.reliable_tx.send(pkt).is_ok()
    }
}

/// 发送单个闭合 GOP 视频分段（独立 QUIC 单向流）：
/// - 正常收尾调用 `finish()` (`FIN`)；
/// - 模拟或触发过期滞留中止时调用 `reset(VIDEO_RESET_STALE_SEGMENT)` (`RESET_STREAM`)。
pub async fn send_closed_gop_segment(
    conn: &Connection,
    header: &VideoSegmentHeader,
    frames: &[EncodedAccessUnit],
    abort_after_frame: Option<usize>,
) -> Result<()> {
    let mut send = conn
        .open_uni()
        .await
        .map_err(|e| NnError::Transport(format!("open_uni 失败: {e}")))?;
    let _ = send.set_priority(STREAM_PRIORITY_VIDEO);
    write_stream_kind(&mut send, StreamKind::VideoSegment).await?;
    write_video_segment_header(&mut send, header).await?;

    for (idx, frame) in frames.iter().enumerate() {
        write_video_frame(&mut send, frame).await?;
        if abort_after_frame == Some(idx + 1) {
            let _ = send.reset(VIDEO_RESET_STALE_SEGMENT.into());
            return Ok(());
        }
    }

    send.finish()
        .map_err(|e| NnError::Transport(format!("video stream finish 失败: {e}")))?;
    Ok(())
}

/// 接收单条闭合 GOP 视频单向流，经 `VideoReceiverHub` 校验参考链后交付解码器：
/// - 正常 `FIN` 返回 `ended_by_reset = false`；
/// - 收到对端 `RESET_STREAM`（无论在读流头、分段头还是帧体期间，RFC 9000 均会直接丢弃未读缓冲）时
///   安全退出（`ended_by_reset = true`），绝不交付孤立损坏帧。
pub async fn receive_video_segment(
    mut recv: RecvStream,
    hub: Arc<Mutex<VideoReceiverHub>>,
) -> Result<SegmentRxSummary> {
    let kind = match read_stream_kind(&mut recv).await {
        Ok(k) => k,
        Err(NnError::Io(_)) => {
            return Ok(SegmentRxSummary {
                window_epoch: 0,
                segment_id: 0,
                frames_delivered: 0,
                ended_by_reset: true,
            });
        }
        Err(other) => return Err(other),
    };
    if kind != StreamKind::VideoSegment {
        return Err(NnError::Protocol(format!(
            "单向流类型期望 VideoSegment，收到 {kind:?}"
        )));
    }
    let seg_hdr = match read_video_segment_header(&mut recv).await {
        Ok(h) => h,
        Err(NnError::Io(_)) => {
            return Ok(SegmentRxSummary {
                window_epoch: 0,
                segment_id: 0,
                frames_delivered: 0,
                ended_by_reset: true,
            });
        }
        Err(other) => return Err(other),
    };
    let mut frames_delivered = 0u64;
    let mut ended_by_reset = false;

    loop {
        match read_video_frame(&mut recv, &seg_hdr).await {
            Ok(Some(au)) => {
                let accepted = {
                    let mut guard = hub.lock().await;
                    guard.accept_for_decode(&au)
                };
                if accepted {
                    frames_delivered += 1;
                }
            }
            Ok(None) => break, // 正常 FIN
            Err(NnError::Io(_)) => {
                // 对端对过期分段发出了 RESET_STREAM：视为受控分段中止，等待新 IDR 分段
                ended_by_reset = true;
                break;
            }
            Err(other) => return Err(other),
        }
    }

    Ok(SegmentRxSummary {
        window_epoch: seg_hdr.window_epoch,
        segment_id: seg_hdr.segment_id,
        frames_delivered,
        ended_by_reset,
    })
}

/// 接收弱网 GF(256) RS-FEC QUIC Datagram，在凑齐 `k` 片时 0-RTT 原地数学还原整帧，
/// 并通过共享 `VideoReceiverHub::accept_fec_recovered` 与主单向视频流无锁幂等去重。
pub async fn run_fec_datagram_receiver<F>(
    conn: Connection,
    hub: Arc<Mutex<VideoReceiverHub>>,
    mut on_frame: F,
) where
    F: FnMut(EncodedAccessUnit),
{
    let mut reassembler = FecFrameReassembler::default();
    while let Ok(raw) = conn.read_datagram().await {
        if raw.first().copied() != Some(FEC_DATAGRAM_MAGIC) {
            continue;
        }
        if let Ok(Some(au)) = reassembler.push_datagram_au(&raw) {
            let accepted = hub.lock().await.accept_fec_recovered(&au);
            if accepted {
                on_frame(au);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn spawn_host(
        identity: &DeviceIdentity,
        trust: TrustStore,
    ) -> (
        NnEndpoint,
        Arc<Mutex<HostState>>,
        tokio::task::JoinHandle<()>,
    ) {
        let ep = NnEndpoint::bind(identity, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();
        let state = Arc::new(Mutex::new(HostState::new(ep.id(), trust)));
        let ep_accept = ep.endpoint().clone();
        let st_accept = Arc::clone(&state);
        let task = tokio::spawn(async move {
            while let Some(incoming) = ep_accept.accept().await {
                let st = Arc::clone(&st_accept);
                tokio::spawn(async move {
                    if let Ok(conn) = incoming.await {
                        let _ = handle_host_connection(conn, st).await;
                    }
                });
            }
        });
        (ep, state, task)
    }

    #[tokio::test]
    async fn d1_full_e2e_security_and_isolation_gate() {
        let host_id = DeviceIdentity::generate();
        let ctrl_id = DeviceIdentity::generate();
        let readonly_id = DeviceIdentity::generate();

        let (host_ep, host_state, host_task) = spawn_host(&host_id, TrustStore::default()).await;
        let ctrl_ep = NnEndpoint::bind(&ctrl_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();
        let ro_ep = NnEndpoint::bind(&readonly_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();

        // 1. 签发全权限与只读两张一次性票据
        let full_ticket = host_ep
            .issue_ticket(60, PermissionMask::FULL_CONTROL)
            .unwrap();
        let ro_ticket = host_ep
            .issue_ticket(60, PermissionMask::READ_ONLY)
            .unwrap();
        {
            let mut st = host_state.lock().await;
            st.tickets.register(full_ticket.clone());
            st.tickets.register(ro_ticket.clone());
        }

        // 2. 正常带外票据首次配对 + Ping + InputLease + 拒绝旧代输入
        let mut session = ControllerSession::connect_with_ticket(
            &ctrl_ep,
            &full_ticket,
            "macbook-ctrl",
            PermissionMask::FULL_CONTROL,
        )
        .await
        .unwrap();
        let rtt = session.ping(1).await.unwrap();
        assert!(rtt < Duration::from_secs(2));
        let paths = session.paths();
        assert!(paths.iter().any(|p| p.is_direct_ip));

        let lease_id = session.acquire_input_lease(5000).await.unwrap();
        assert!(lease_id >= 1);
        // 合法输入通过
        session
            .send_input(
                session.session_epoch,
                1,
                1,
                1,
                InputAction::KeyDown { scancode: 0x04 },
            )
            .await
            .unwrap();
        // 旧代输入拒绝
        assert!(session
            .send_input(
                session.session_epoch - 1,
                1,
                1,
                2,
                InputAction::KeyDown { scancode: 0x05 },
            )
            .await
            .is_err());
        drop(session);

        // 3. 重放同一一次性票据必须被拒
        let replay = ControllerSession::connect_with_ticket(
            &ctrl_ep,
            &full_ticket,
            "macbook-ctrl",
            PermissionMask::FULL_CONTROL,
        )
        .await;
        assert!(
            matches!(replay, Err(NnError::Unauthorized(_))),
            "expected Unauthorized on replay, got: {:?}",
            replay.as_ref().err()
        );

        // 4. 只读票据可连但严禁获取 InputLease 或注入输入
        let mut ro_session = ControllerSession::connect_with_ticket(
            &ro_ep,
            &ro_ticket,
            "viewer-only",
            PermissionMask::FULL_CONTROL,
        )
        .await
        .unwrap();
        assert_eq!(ro_session.granted_permissions, PermissionMask::READ_ONLY);
        assert!(ro_session.acquire_input_lease(5000).await.is_err());
        assert!(ro_session
            .send_input(
                ro_session.session_epoch,
                1,
                1,
                1,
                InputAction::MouseClick {
                    button: 1,
                    norm_x: 0.5,
                    norm_y: 0.5,
                },
            )
            .await
            .is_err());
        drop(ro_session);

        // 5. 持久化身份免票据重连成功
        let mut host_addr = EndpointAddr::new(host_ep.id());
        for a in host_ep.allowed_direct_addrs() {
            host_addr = host_addr.with_ip_addr(*a);
        }
        let mut reconnected = ControllerSession::connect_persisted(
            &ctrl_ep,
            &host_addr,
            "macbook-ctrl",
            PermissionMask::FULL_CONTROL,
        )
        .await
        .unwrap();
        reconnected.ping(2).await.unwrap();
        drop(reconnected);

        // 6. 撤销控制端授权后，重连必须立即被拒
        {
            let mut st = host_state.lock().await;
            assert!(st.trust.revoke_controller(&ctrl_ep.id()));
        }
        let after_revoke = ControllerSession::connect_persisted(
            &ctrl_ep,
            &host_addr,
            "macbook-ctrl",
            PermissionMask::FULL_CONTROL,
        )
        .await;
        assert!(matches!(after_revoke, Err(NnError::Unauthorized(_))));

        // 7. 同进程反向未授权控制（OpenUU #22 防护）：
        //    即使 ctrl 信任表把 host 记作 known_remote_host，host 反向连入 ctrl 也必须被拒！
        let mut ctrl_trust = TrustStore::default();
        ctrl_trust.upsert_known_host(
            host_ep.id(),
            "known-host",
            host_ep.allowed_direct_addrs().to_vec(),
            vec![],
        );
        let (ctrl_as_host_ep, _ctrl_state, ctrl_host_task) =
            spawn_host(&ctrl_id, ctrl_trust).await;
        let mut ctrl_addr = EndpointAddr::new(ctrl_as_host_ep.id());
        for a in ctrl_as_host_ep.allowed_direct_addrs() {
            ctrl_addr = ctrl_addr.with_ip_addr(*a);
        }
        let reverse_attack = ControllerSession::connect_persisted(
            &host_ep,
            &ctrl_addr,
            "malicious-host-reverse",
            PermissionMask::FULL_CONTROL,
        )
        .await;
        assert!(matches!(reverse_attack, Err(NnError::Unauthorized(_))));

        host_task.abort();
        ctrl_host_task.abort();
        ctrl_as_host_ep.close().await;
        ro_ep.close().await;
        ctrl_ep.close().await;
        host_ep.close().await;
    }

    #[tokio::test]
    async fn d3_concurrent_closed_gop_video_reset_and_input_echo_gate() {
        let host_id = DeviceIdentity::generate();
        let ctrl_id = DeviceIdentity::generate();

        let host_ep = NnEndpoint::bind_with_congestion(
            &host_id,
            NetworkPolicy::LoopbackOnly,
            CongestionMode::Bbr3,
        )
        .await
        .unwrap();
        let ctrl_ep = NnEndpoint::bind_with_congestion(
            &ctrl_id,
            NetworkPolicy::LoopbackOnly,
            CongestionMode::Bbr3,
        )
        .await
        .unwrap();

        let host_state = Arc::new(Mutex::new(HostState::new(host_ep.id(), TrustStore::default())));
        let ticket = host_ep
            .issue_ticket(60, PermissionMask::FULL_CONTROL)
            .unwrap();
        host_state.lock().await.tickets.register(ticket.clone());

        let ep_accept = host_ep.endpoint().clone();
        let st_accept = Arc::clone(&host_state);
        let server = tokio::spawn(async move {
            while let Some(incoming) = ep_accept.accept().await {
                let st = Arc::clone(&st_accept);
                tokio::spawn(async move {
                    if let Ok(conn) = incoming.await {
                        let _ = handle_host_connection(conn, st).await;
                    }
                });
            }
        });

        let mut sess = ControllerSession::connect_with_ticket(
            &ctrl_ep,
            &ticket,
            "bench-ctrl",
            PermissionMask::FULL_CONTROL,
        )
        .await
        .unwrap();

        // 触发 2 个并发窗口 × 每窗 3 个闭合 GOP 分段 × 每段 6 帧，并在窗 1 段 1 注入 RESET_STREAM
        let planned = sess.start_video_bench(2, 3, 6, 16 * 1024, true).await.unwrap();
        assert_eq!(planned, 6);

        let hub = Arc::new(Mutex::new(VideoReceiverHub::default()));
        let conn_rx = sess.conn.clone();
        let hub_rx = Arc::clone(&hub);
        let rx_task = tokio::spawn(async move {
            let mut summaries = Vec::new();
            for _ in 0..planned {
                let stream = conn_rx.accept_uni().await.unwrap();
                let h = Arc::clone(&hub_rx);
                summaries.push(tokio::spawn(async move {
                    receive_video_segment(stream, h).await.unwrap()
                }));
            }
            let mut out = Vec::new();
            for t in summaries {
                out.push(t.await.unwrap());
            }
            out
        });

        // 同步高频发送 20 次控制面 Ping 回显，验证视频并发流下控制面绝不卡死
        for seq in 1..=20 {
            let rtt = sess.ping(seq).await.unwrap();
            assert!(rtt < Duration::from_millis(500));
        }

        let summaries = rx_task.await.unwrap();
        assert_eq!(summaries.len(), 6);
        // 验证窗口 1 和窗口 2 均无孤立 P 帧送入解码器，且均推进到最新闭合 GOP 分段 3
        let hub_guard = hub.lock().await;
        let w1 = hub_guard.stats(1).unwrap();
        let w2 = hub_guard.stats(2).unwrap();
        assert_eq!(w1.rejected_orphan_p_frames, 0);
        assert_eq!(w2.rejected_orphan_p_frames, 0);
        assert_eq!(w1.highest_segment_id(), 3);
        assert_eq!(w2.highest_segment_id(), 3);
        // 并发接收时，若新分段 3 的 IDR 先到，旧分段 2 未读帧会被正确按 stale 淘汰，因此总计 >= 12 且最新段 >= 6
        assert!(w1.delivered_frames >= 6);
        assert!(w1.delivered_frames + w1.rejected_stale_segment_frames >= 12);
        assert!(w2.delivered_frames >= 6);
        assert_eq!(w2.delivered_frames + w2.rejected_stale_segment_frames, 18);

        drop(hub_guard);
        drop(sess);
        server.abort();
        ctrl_ep.close().await;
        host_ep.close().await;
    }

    #[tokio::test]
    async fn fast_path_datagram_and_binary_input_delivers_with_zero_ack_wait() {
        use std::sync::atomic::{AtomicU64, Ordering};

        struct CountingHooks {
            moves: AtomicU64,
            keys: AtomicU64,
            imes: AtomicU64,
        }
        impl HostHooks for CountingHooks {
            fn on_input(&self, _w: u64, _g: u64, action: &InputAction) {
                match action {
                    InputAction::MouseMove { .. } => {
                        self.moves.fetch_add(1, Ordering::Relaxed);
                    }
                    InputAction::KeyDown { .. } | InputAction::KeyUp { .. } => {
                        self.keys.fetch_add(1, Ordering::Relaxed);
                    }
                    InputAction::ImeCommit { .. } => {
                        self.imes.fetch_add(1, Ordering::Relaxed);
                    }
                    _ => {}
                }
            }
        }

        let host_id = DeviceIdentity::generate();
        let ctrl_id = DeviceIdentity::generate();
        let (host_ep, host_state, host_task) = spawn_host(&host_id, TrustStore::default()).await;
        let hooks = Arc::new(CountingHooks {
            moves: AtomicU64::new(0),
            keys: AtomicU64::new(0),
            imes: AtomicU64::new(0),
        });
        host_state.lock().await.hooks = Some(hooks.clone());

        let ticket = host_ep
            .issue_ticket(60, PermissionMask::FULL_CONTROL)
            .unwrap();
        host_state.lock().await.tickets.register(ticket.clone());

        let ctrl_ep = NnEndpoint::bind(&ctrl_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();
        let mut sess = ControllerSession::connect_with_ticket(
            &ctrl_ep,
            &ticket,
            "fast-input-test",
            PermissionMask::FULL_CONTROL,
        )
        .await
        .unwrap();
        sess.acquire_input_lease(10_000).await.unwrap();

        let fast = sess.create_fast_input_sender();
        // 连续高频无阻塞发送 100 次 Datagram 鼠标移动 + 20 次二进制键盘 + 1 次 IME
        for seq in 1..=100u64 {
            assert!(fast.send_fast(
                1,
                1,
                seq,
                InputAction::MouseMove {
                    norm_x: (seq as f32) / 100.0,
                    norm_y: 0.5,
                },
            ));
        }
        for seq in 101..=120u64 {
            assert!(fast.send_fast(1, 1, seq, InputAction::KeyDown { scancode: 0x04 }));
        }
        assert!(fast.send_fast(
            1,
            1,
            121,
            InputAction::ImeCommit {
                utf8: "极速中文".into(),
            }
        ));

        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(hooks.moves.load(Ordering::Relaxed) >= 50);
        assert_eq!(hooks.keys.load(Ordering::Relaxed), 20);
        assert_eq!(hooks.imes.load(Ordering::Relaxed), 1);

        drop(fast);
        drop(sess);
        host_task.abort();
        ctrl_ep.close().await;
        host_ep.close().await;
    }

    #[tokio::test]
    async fn fec_datagram_zero_rtt_recovery_and_dedup_over_real_quic() {
        let host_id = DeviceIdentity::generate();
        let ctrl_id = DeviceIdentity::generate();
        let (host_ep, host_state, host_task) = spawn_host(&host_id, TrustStore::default()).await;
        let ticket = host_ep
            .issue_ticket(60, PermissionMask::FULL_CONTROL)
            .unwrap();
        host_state.lock().await.tickets.register(ticket.clone());

        let ctrl_ep = NnEndpoint::bind(&ctrl_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();
        let sess = ControllerSession::connect_with_ticket(
            &ctrl_ep,
            &ticket,
            "fec-rx-test",
            PermissionMask::FULL_CONTROL,
        )
        .await
        .unwrap();

        let hub = Arc::new(Mutex::new(VideoReceiverHub::default()));
        let delivered = Arc::new(Mutex::new(Vec::<u64>::new()));

        let hub_rx = Arc::clone(&hub);
        let del_rx = Arc::clone(&delivered);
        let fec_task = tokio::spawn(run_fec_datagram_receiver(
            sess.conn.clone(),
            hub_rx,
            move |au| {
                if let Ok(mut v) = del_rx.try_lock() {
                    v.push(au.frame_seq);
                }
            },
        ));

        // 构造真实 IDR(seq=1) + P(seq=2) 帧，经 FEC 编码后模拟连续丢掉前 2 片再喂给本地 Hub
        let idr = EncodedAccessUnit {
            window_epoch: 1,
            geometry_epoch: 1,
            codec_config_gen: 1,
            segment_id: 1,
            frame_seq: 1,
            pts_us: 16_666,
            codec: VideoCodec::H264_8Bit,
            kind: FrameKind::IdrWithConfig,
            coded_width: 1920,
            coded_height: 1088,
            visible_width: 1920,
            visible_height: 1080,
            payload: Bytes::from(vec![0xAB; 12_000]),
        };
        let p2 = EncodedAccessUnit {
            frame_seq: 2,
            pts_us: 33_332,
            kind: FrameKind::Predicted,
            payload: Bytes::from(vec![0xCD; 8_000]),
            ..idr.clone()
        };
        let p4_gap = EncodedAccessUnit {
            frame_seq: 4,
            pts_us: 66_664,
            kind: FrameKind::Predicted,
            payload: Bytes::from(vec![0xEF; 4_000]),
            ..idr.clone()
        };

        // 验证 accept_fec_recovered 与 accept_for_decode 联合幂等去重且严禁跳号破坏 DPB
        {
            let mut h = hub.lock().await;
            assert!(h.accept_fec_recovered(&idr));
            assert!(!h.accept_for_decode(&idr)); // 可靠流迟到的重复 IDR 自动幂等去重
            assert!(!h.accept_fec_recovered(&p4_gap)); // 跳号 P 帧绝不抢先交付
            assert!(h.accept_fec_recovered(&p2)); // 连续下一 P 帧 0-RTT 抢先交付
            assert!(!h.accept_for_decode(&p2)); // 可靠流迟到重复 P 帧自动去重
            assert_eq!(h.stats(1).unwrap().fec_recovered_frames, 2);
            assert_eq!(h.stats(1).unwrap().delivered_frames, 2);
        }

        fec_task.abort();
        drop(sess);
        host_task.abort();
        ctrl_ep.close().await;
        host_ep.close().await;
    }

    #[tokio::test]
    async fn e2e_quic_audio_stream_and_file_transfer() {
        use crate::audio::{read_audio_packet, AudioPacket, AUDIO_SAMPLE_RATE};
        use std::sync::Mutex as StdMutex;

        struct FileSpy {
            files: Arc<StdMutex<Vec<ReceivedFileInfo>>>,
        }
        impl HostHooks for FileSpy {
            fn on_file_received(&self, info: &ReceivedFileInfo) {
                self.files.lock().unwrap().push(info.clone());
            }
        }

        let tmp = std::env::temp_dir().join(format!(
            "nnremote-e2e-af-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dl_dir = tmp.join("downloads");
        std::fs::create_dir_all(&tmp).unwrap();
        let src_file = tmp.join("测试传输.txt");
        let payload = b"NNRemote zero-trust BLAKE3 chunked file transfer payload!".repeat(4000);
        std::fs::write(&src_file, &payload).unwrap();

        let host_id = DeviceIdentity::generate();
        let ctrl_id = DeviceIdentity::generate();
        let host_ep = NnEndpoint::bind(&host_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();
        let ctrl_ep = NnEndpoint::bind(&ctrl_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();

        let mut host_state = HostState::new(host_ep.id(), TrustStore::default());
        host_state.downloads_dir = dl_dir.clone();
        let received_files = Arc::new(StdMutex::new(Vec::new()));
        host_state.hooks = Some(Arc::new(FileSpy {
            files: Arc::clone(&received_files),
        }));
        let ticket = host_ep.issue_ticket(60, PermissionMask::FULL_CONTROL).unwrap();
        host_state.tickets.register(ticket.clone());
        let audio_tx = host_state.audio_sender();
        let state = Arc::new(Mutex::new(host_state));

        let host_task = tokio::spawn({
            let ep = host_ep.endpoint().clone();
            let st = Arc::clone(&state);
            async move {
                let conn = ep.accept().await.unwrap().await.unwrap();
                let _ = handle_host_connection(conn, st).await;
            }
        });

        let sess = ControllerSession::connect_with_ticket(
            &ctrl_ep,
            &ticket,
            "audio-file-ctrl",
            PermissionMask::FULL_CONTROL,
        )
        .await
        .unwrap();
        assert!(sess.is_alive());

        // 1. 推送一帧 48kHz 音频并通过独立 StreamKind::Audio 接收解码
        let conn_rx = sess.conn.clone();
        let audio_rx_task = tokio::spawn(async move {
            loop {
                let Ok(mut uni) = conn_rx.accept_uni().await else {
                    break None;
                };
                if read_stream_kind(&mut uni).await.ok() == Some(StreamKind::Audio) {
                    break read_audio_packet(&mut uni).await.ok().flatten();
                }
            }
        });
        tokio::time::sleep(Duration::from_millis(60)).await;
        let pcm: Vec<i16> = (0..1920)
            .map(|i| (((i as f64 / 48.0).sin()) * 16_000.0) as i16)
            .collect();
        let pkt = AudioPacket::encode_pcm_if_audible(42_000, AUDIO_SAMPLE_RATE, 2, &pcm).unwrap();
        audio_tx.send(Arc::new(pkt)).unwrap();
        let got_audio = tokio::time::timeout(Duration::from_secs(3), audio_rx_task)
            .await
            .unwrap()
            .unwrap()
            .expect("应收到音频包");
        assert_eq!(got_audio.pts_us, 42_000);
        assert_eq!(got_audio.decode_to_pcm().unwrap().len(), 1920);

        // 2. 通过 StreamKind::Bulk 发送文件并验证 Host 侧 BLAKE3 落盘
        let hdr = sess.send_file(&src_file, |_, _| {}).await.unwrap();
        assert_eq!(hdr.filename, "测试传输.txt");
        let mut ok_file = None;
        for _ in 0..40 {
            if let Some(f) = received_files.lock().unwrap().first().cloned() {
                ok_file = Some(f);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let info = ok_file.expect("Host 应收到并落盘文件");
        assert_eq!(info.total_bytes as usize, payload.len());
        assert_eq!(std::fs::read(&info.saved_path).unwrap(), payload);

        drop(sess);
        host_task.abort();
        ctrl_ep.close().await;
        host_ep.close().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn fixed_udp_port_bind_and_nat_diagnostics_classification() {
        // 先借系统分配一个空闲回环 UDP 端口再释放，用于确定性验证固定端口绑定
        let probe_sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let fixed_port = probe_sock.local_addr().unwrap().port();
        drop(probe_sock);

        let id = DeviceIdentity::generate();
        let ep = NnEndpoint::bind_with_port(&id, NetworkPolicy::LoopbackOnly, fixed_port)
            .await
            .unwrap();
        assert_eq!(ep.local_udp_port(), fixed_port);
        assert!(!ep.portmapper_enabled());
        let diag = ep.nat_diagnostics(None);
        assert_eq!(diag.local_udp_port, fixed_port);
        assert_eq!(diag.diag_code, "PRIVATE_POLICY_ONLY");
        ep.close().await;

        // 覆盖全部 Parsec 风格 NAT 诊断码分支
        assert_eq!(
            classify_nat_diag_code(false, "direct", true, true, false, Some(true), Some(false)),
            "DIRECT_P2P"
        );
        assert_eq!(
            classify_nat_diag_code(false, "relay", true, true, false, Some(true), Some(false)),
            "SYMMETRIC_NAT_RELAY"
        );
        assert_eq!(
            classify_nat_diag_code(false, "relay", true, false, false, None, Some(false)),
            "UDP_BLOCKED_RELAY"
        );
        assert_eq!(
            classify_nat_diag_code(false, "relay", true, true, false, Some(false), Some(false)),
            "RELAY_FALLBACK"
        );
        assert_eq!(
            classify_nat_diag_code(false, "standby", true, true, true, Some(false), Some(false)),
            "READY_IPV6_DIRECT"
        );
        assert_eq!(
            classify_nat_diag_code(false, "standby", true, true, false, Some(false), Some(false)),
            "READY_CONE_NAT"
        );
        assert_eq!(
            classify_nat_diag_code(false, "standby", true, false, false, None, Some(true)),
            "CAPTIVE_PORTAL"
        );
        assert_eq!(
            classify_nat_diag_code(false, "standby", false, false, false, None, None),
            "PROBING"
        );
    }

    #[tokio::test]
    async fn display_scale_rpc_switches_windows_dpi_and_enforces_readonly() {
        struct MockScaleHooks {
            current: std::sync::Mutex<u32>,
        }
        impl HostHooks for MockScaleHooks {
            fn on_get_display_scale(&self, display_index: u32) -> DisplayScaleInfo {
                let cur = *self.current.lock().unwrap();
                DisplayScaleInfo {
                    display_index,
                    supported: true,
                    current_scale_pct: cur,
                    recommended_scale_pct: 150,
                    supported_scales_pct: vec![100, 125, 150, 175, 200],
                }
            }
            fn on_set_display_scale(
                &self,
                display_index: u32,
                scale_pct: u32,
            ) -> Result<DisplayScaleInfo> {
                if ![100, 125, 150, 175, 200].contains(&scale_pct) {
                    return Err(NnError::Protocol("unsupported scale".into()));
                }
                *self.current.lock().unwrap() = scale_pct;
                Ok(self.on_get_display_scale(display_index))
            }
        }

        let host_id = DeviceIdentity::generate();
        let ctrl_id = DeviceIdentity::generate();
        let ro_id = DeviceIdentity::generate();
        let host_ep = NnEndpoint::bind(&host_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();
        let ctrl_ep = NnEndpoint::bind(&ctrl_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();
        let ro_ep = NnEndpoint::bind(&ro_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();

        let mut host_state = HostState::new(host_id.endpoint_id(), TrustStore::default());
        host_state.hooks = Some(Arc::new(MockScaleHooks {
            current: std::sync::Mutex::new(150),
        }));
        let full_ticket = host_ep
            .issue_ticket(300, PermissionMask::FULL_CONTROL)
            .unwrap();
        let ro_ticket = host_ep.issue_ticket(300, PermissionMask::READ_ONLY).unwrap();
        host_state.tickets.register(full_ticket.clone());
        host_state.tickets.register(ro_ticket.clone());
        let shared = Arc::new(Mutex::new(host_state));

        let accept_state = Arc::clone(&shared);
        let accept_ep = host_ep.endpoint().clone();
        let host_task = tokio::spawn(async move {
            for _ in 0..2 {
                if let Some(inc) = accept_ep.accept().await {
                    let st = Arc::clone(&accept_state);
                    tokio::spawn(async move {
                        if let Ok(conn) = inc.await {
                            let _ = handle_host_connection(conn, st).await;
                        }
                    });
                }
            }
        });

        let mut full_sess = ControllerSession::connect_with_ticket(
            &ctrl_ep,
            &full_ticket,
            "macOS-Full",
            PermissionMask::FULL_CONTROL,
        )
        .await
        .unwrap();
        let initial = full_sess.get_display_scale(0).await.unwrap();
        assert!(initial.supported);
        assert_eq!(initial.current_scale_pct, 150);
        assert_eq!(initial.supported_scales_pct, vec![100, 125, 150, 175, 200]);

        let updated = full_sess.set_display_scale(0, 125).await.unwrap();
        assert_eq!(updated.current_scale_pct, 125);

        // Read-Only 会话可以读取当前缩放，但严禁修改宿主机 Windows 缩放！
        let mut ro_sess = ControllerSession::connect_with_ticket(
            &ro_ep,
            &ro_ticket,
            "Web-ReadOnly",
            PermissionMask::FULL_CONTROL,
        )
        .await
        .unwrap();
        let ro_cur = ro_sess.get_display_scale(0).await.unwrap();
        assert_eq!(ro_cur.current_scale_pct, 125);
        assert!(ro_sess.set_display_scale(0, 200).await.is_err());

        host_task.abort();
        ro_ep.close().await;
        ctrl_ep.close().await;
        host_ep.close().await;
    }

    #[tokio::test]
    async fn display_mode_and_stream_prefs_rpc_restores_on_disconnect() {
        use crate::proto::{pick_best_display_mode, DisplayMode};
        use std::sync::atomic::AtomicBool;

        struct MockDisplayHooks {
            cur: std::sync::Mutex<(u32, u32, u32)>,
            native: (u32, u32),
            saved_restore: AtomicBool,
            last_prefs: std::sync::Mutex<Option<StreamPreferences>>,
        }
        impl HostHooks for MockDisplayHooks {
            fn on_get_display_modes(&self, display_index: u32) -> DisplayModesInfo {
                let (w, h, hz) = *self.cur.lock().unwrap();
                DisplayModesInfo {
                    display_index,
                    supported: true,
                    current_width: w,
                    current_height: h,
                    current_refresh_hz: hz,
                    native_width: self.native.0,
                    native_height: self.native.1,
                    modes: vec![
                        DisplayMode { width: 3840, height: 2160, refresh_hz: 60 },
                        DisplayMode { width: 2560, height: 1440, refresh_hz: 120 },
                        DisplayMode { width: 1920, height: 1200, refresh_hz: 60 },
                        DisplayMode { width: 1920, height: 1080, refresh_hz: 120 },
                    ],
                }
            }
            fn on_set_display_mode(
                &self,
                display_index: u32,
                width: u32,
                height: u32,
                refresh_hz: u32,
                restore_on_disconnect: bool,
            ) -> Result<DisplayModesInfo> {
                if width == 0 && height == 0 {
                    *self.cur.lock().unwrap() = (self.native.0, self.native.1, 60);
                    self.saved_restore.store(false, Ordering::SeqCst);
                    return Ok(self.on_get_display_modes(display_index));
                }
                let snap = self.on_get_display_modes(display_index);
                let chosen = pick_best_display_mode(&snap.modes, width, height, refresh_hz)
                    .ok_or_else(|| NnError::Protocol("no mode".into()))?;
                *self.cur.lock().unwrap() = (chosen.width, chosen.height, chosen.refresh_hz);
                if restore_on_disconnect {
                    self.saved_restore.store(true, Ordering::SeqCst);
                }
                Ok(self.on_get_display_modes(display_index))
            }
            fn on_set_stream_preferences(&self, prefs: StreamPreferences) {
                *self.last_prefs.lock().unwrap() = Some(prefs);
            }
            fn on_session_disconnected(&self) {
                if self.saved_restore.swap(false, Ordering::SeqCst) {
                    *self.cur.lock().unwrap() = (self.native.0, self.native.1, 60);
                }
            }
        }

        let host_id = DeviceIdentity::generate();
        let ctrl_id = DeviceIdentity::generate();
        let host_ep = NnEndpoint::bind(&host_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();
        let ctrl_ep = NnEndpoint::bind(&ctrl_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();

        let hooks = Arc::new(MockDisplayHooks {
            cur: std::sync::Mutex::new((3840, 2160, 60)),
            native: (3840, 2160),
            saved_restore: AtomicBool::new(false),
            last_prefs: std::sync::Mutex::new(None),
        });
        let mut host_state = HostState::new(host_id.endpoint_id(), TrustStore::default());
        host_state.hooks = Some(Arc::clone(&hooks) as Arc<dyn HostHooks>);
        let ticket = host_ep
            .issue_ticket(300, PermissionMask::FULL_CONTROL)
            .unwrap();
        host_state.tickets.register(ticket.clone());
        let shared = Arc::new(Mutex::new(host_state));

        let accept_state = Arc::clone(&shared);
        let accept_ep = host_ep.endpoint().clone();
        let host_task = tokio::spawn(async move {
            if let Some(inc) = accept_ep.accept().await {
                if let Ok(conn) = inc.await {
                    let _ = handle_host_connection(conn, accept_state).await;
                }
            }
        });

        let mut sess = ControllerSession::connect_with_ticket(
            &ctrl_ep,
            &ticket,
            "macOS-Client",
            PermissionMask::FULL_CONTROL,
        )
        .await
        .unwrap();

        let modes = sess.get_display_modes(0).await.unwrap();
        assert_eq!((modes.current_width, modes.current_height), (3840, 2160));
        // 模拟 16:10 MacBook 请求匹配 1728×1117 -> 自动挑中 1920×1200（同 16:10 比例）
        let switched = sess.set_display_mode(0, 1728, 1117, 60, true).await.unwrap();
        assert_eq!((switched.current_width, switched.current_height), (1920, 1200));

        let applied = sess
            .set_stream_preferences(StreamPreferences {
                max_fps: 120,
                max_bitrate_mbps: 35,
                show_remote_cursor: true,
            })
            .await
            .unwrap();
        assert_eq!(applied.max_fps, 120);
        assert_eq!(applied.max_bitrate_mbps, 35);
        assert!(applied.show_remote_cursor);
        assert_eq!(*hooks.last_prefs.lock().unwrap(), Some(applied));

        // 断开连接 -> Host 侧自动触发 on_session_disconnected 恢复原生 3840×2160
        drop(sess);
        ctrl_ep.close().await;
        let _ = tokio::time::timeout(Duration::from_secs(2), host_task).await;
        assert_eq!(*hooks.cur.lock().unwrap(), (3840, 2160, 60));
        host_ep.close().await;
    }

    #[tokio::test]
    async fn host_active_sessions_telemetry_and_kick_work() {
        let host_id = DeviceIdentity::generate();
        let ctrl_id = DeviceIdentity::generate();
        let host_ep = NnEndpoint::bind(&host_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();
        let ctrl_ep = NnEndpoint::bind(&ctrl_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();

        let mut host_state = HostState::new(host_id.endpoint_id(), TrustStore::default());
        let ticket = host_ep
            .issue_ticket(300, PermissionMask::FULL_CONTROL)
            .unwrap();
        host_state.tickets.register(ticket.clone());
        let shared = Arc::new(Mutex::new(host_state));

        let accept_state = Arc::clone(&shared);
        let accept_ep = host_ep.endpoint().clone();
        let host_task = tokio::spawn(async move {
            if let Some(inc) = accept_ep.accept().await {
                if let Ok(conn) = inc.await {
                    let _ = handle_host_connection(conn, accept_state).await;
                }
            }
        });

        let mut sess = ControllerSession::connect_with_ticket(
            &ctrl_ep,
            &ticket,
            "My-MacBook-Pro",
            PermissionMask::FULL_CONTROL,
        )
        .await
        .unwrap();
        let _ = sess.ping(1).await.unwrap();

        // 1. Host 侧能看到实时连入的控制端设备名称、延迟、权限与字节统计
        let active = shared.lock().await.active_sessions_snapshot();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].client_label, "My-MacBook-Pro");
        assert!(!active[0].read_only);
        assert!(active[0].tx_bytes > 0 || active[0].rx_bytes > 0);
        let sid = active[0].session_id;

        // 2. Controller 侧能采集实时链路遥测
        let tel = sess.telemetry_snapshot();
        assert!(!tel.is_relay);
        assert!(tel.rx_bytes_total > 0 && tel.tx_bytes_total > 0);

        // 3. Host 侧主动一键踢断在线控制端会话 -> 控制端立即感知断连，在线列表归零
        assert!(shared.lock().await.disconnect_session(sid));
        let _ = tokio::time::timeout(Duration::from_secs(2), host_task).await;
        assert!(shared.lock().await.active_sessions_snapshot().is_empty());

        drop(sess);
        ctrl_ep.close().await;
        host_ep.close().await;
    }
}
