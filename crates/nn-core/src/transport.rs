mod host_video;
#[cfg(test)]
mod video_tests;
use crate::{CaptureSpec, VideoPublisher};
use host_video::VideoPeer;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use iroh::endpoint::transports::{
    Addr as IrohTransportAddr, PathSelection, PathSelectionContext, PathSelectionData, PathSelector,
};
use iroh::endpoint::{
    presets, BindOpts, Connection, PortmapperConfig, QuicTransportConfig, RecvStream,
};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, TransportAddr, Watcher};
use noq_proto::congestion::{Bbr3Config, CubicConfig};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::{info, warn};

use crate::abr::{AbrController, AbrObservation};
use crate::audio::{write_audio_packet, AudioPacket};
use crate::error::{NnError, Result};
use crate::fec::{FecFrameReassembler, FEC_DATAGRAM_MAGIC};
use crate::file_transfer::{
    default_downloads_dir, receive_file_stream, send_file_stream, FileTransferHeader,
    ReceivedFileInfo,
};
use crate::identity::{
    compute_channel_binding_proof, compute_reconnect_binding_proof, constant_time_eq,
    now_unix_secs, DeviceIdentity, PairingTicket, PermissionMask, TicketRegistry, TrustStore,
};
use crate::media::{
    read_video_frame, read_video_segment_header, write_video_frame, write_video_segment_header,
    EncodedAccessUnit, FrameKind, NegotiatedVideoProfile, VideoCodec, VideoColorSpace,
    VideoReceiverHub, VideoSegmentHeader, VIDEO_RESET_STALE_SEGMENT,
};
pub use host_video::notify_display_color_change;
use crate::policy::{
    compact_ticket_addrs, discover_bind_targets, extract_allowed_direct_addrs, NetworkPolicy,
};
use crate::proto::{
    read_control_msg, read_fast_input, read_stream_kind, write_control_msg, write_fast_input,
    write_stream_kind, AuthMode, CodecCapabilities, ControlMsg, DisplayModesInfo, DisplayScaleInfo,
    FastInputPacket, InputAction, StreamKind, StreamPreferences, ALPN, MAX_CONTROL_FRAME_BYTES,
    PROTOCOL_MAJOR, PROTOCOL_MINOR, TLS_EXPORTER_LABEL,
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

/// `NnEndpoint` 启动选项（支持切换拥塞控制算法、可选固定 UDP 监听端口与本地发现）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndpointBindOptions {
    pub congestion: CongestionMode,
    /// 可选固定 UDP 监听端口（`0` = 系统自动分配；非零如 `8000` 便于路由器端口转发，实现类似 Parsec 的 100% 稳定直连）。
    pub udp_port: u16,
    /// 被控端自动模式（`udp_port == 0`）优先绑定由 `EndpointId` 派生的稳定端口，冲突时自动回退系统随机端口 `0`。
    pub prefer_stable_port: bool,
    /// 是否在允许的局域网/Tailscale 网卡上启动 `NND1` 本地发现应答器（仅被控端 Host 开启）。
    pub enable_local_discovery: bool,
    /// 是否在绑定后短暂等待 Home Relay 就绪（被控端启动签发带中继 URL 的票据时开启；控制端直连拨号不阻塞）。
    pub wait_for_relay_online: bool,
}

impl Default for EndpointBindOptions {
    fn default() -> Self {
        Self {
            congestion: CongestionMode::Bbr3,
            udp_port: 0,
            prefer_stable_port: false,
            enable_local_discovery: false,
            wait_for_relay_online: false,
        }
    }
}

/// 实时路径观测快照（用于展示直连 vs 中继，以及各通道实时速度、延迟与最大带宽）。
#[derive(Debug, Clone, Serialize)]
pub struct PathSnapshot {
    pub remote_addr: String,
    pub is_selected: bool,
    pub is_direct_ip: bool,
    pub is_relay: bool,
    pub rtt_ms: f64,
    /// 当前该通道实时下行速率（bps）。
    pub rx_bps: u64,
    /// 当前该通道实时上行速率（bps）。
    pub tx_bps: u64,
    /// 当前会话该通道实测最高速率（bps）。
    pub peak_bps: u64,
    /// 该通道可用/估算最大带宽（bps）：优先使用 Host 发送侧实测 BBRv3 瓶颈带宽或主动测速结果；
    /// 尚未实测时为协议/BDP 上限（由 `bandwidth_measured` 明确区分）。
    pub max_bandwidth_bps: u64,
    /// 该通道协议硬顶带宽（bps：中继 12 Mbps，直连最高 500 Mbps）。
    pub protocol_cap_bps: u64,
    /// 当前拥塞窗口（bytes）。
    pub cwnd_bytes: u64,
    /// 该通道丢包率（百分比 0.0..=100.0）。
    pub loss_pct: f32,
    /// 若为 `true`，表示来自本地 `NND1` 实测可达的备选通道（尚未切换到 QUIC 主路径）。
    pub is_probed_candidate: bool,
    /// Host 发送侧实测 BBRv3 瓶颈带宽（bps，0 表示暂无有效非空闲实测样本）。
    pub host_bbr_bandwidth_bps: u64,
    /// Host 发送侧观测到的排队延迟膨胀 ΔRTT（ms）。
    pub queue_delay_ms: f64,
    /// `true` 表示 `max_bandwidth_bps` 来自真实流量/主动测速测量，而非仅协议上限。
    pub bandwidth_measured: bool,
    /// `true` 表示该通道属于「低延迟但低带宽」受限通道（延迟 < 25ms 且实测带宽 < 35 Mbps）。
    pub is_low_bandwidth_trap: bool,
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

/// 策略级 QUIC 多路径选择器：
/// 1. 严格执行 `NetworkPolicy` 边界——例如 `PublicP2P` 绝不允许在打洞阶段“串线”切到局域网私网段或 Tailscale IP；
/// 2. 消除 iroh 默认 `-3ms` IPv6 偏置导致的“慢速 Tailscale IPv6 压过千兆有线局域网 IPv4 / Tailscale IPv4”问题；
/// 3. 同级路径保留 5ms 粘滞防抖，跨级切换（中继 -> 直连，或当前路径被策略禁止）立即生效。
#[derive(Debug, Clone)]
pub(crate) struct PolicyPathSelector {
    policy: NetworkPolicy,
}

impl PolicyPathSelector {
    pub(crate) fn new(policy: NetworkPolicy) -> Self {
        Self { policy }
    }

    pub(crate) fn classify_allowed(&self, remote: &IrohTransportAddr) -> Option<(u8, i128)> {
        match remote {
            IrohTransportAddr::Ip(sock) => {
                let ip = sock.ip();
                if !self.policy.is_ip_allowed(ip) {
                    return None;
                }
                let bias_ms: i128 = match self.policy {
                    NetworkPolicy::Auto | NetworkPolicy::AllowSelfHostedWan { .. } => {
                        if crate::policy::is_lan_private_ip(ip) {
                            -2 // 局域网无隧道封装且 MTU 1500，在相近延迟下略优先
                        } else if crate::policy::is_tailscale_ip(ip) {
                            if ip.is_ipv4() { 0 } else { 1 }
                        } else if ip.is_ipv6() {
                            1
                        } else {
                            2
                        }
                    }
                    NetworkPolicy::LanAndTailnet => {
                        if crate::policy::is_lan_private_ip(ip) {
                            -2
                        } else if ip.is_ipv4() {
                            0
                        } else {
                            1
                        }
                    }
                    NetworkPolicy::TailnetOnly => {
                        // 实测 Tailscale IPv4 吞吐显著高于 IPv6，避免默认 IPv6 偏置反客为主
                        if ip.is_ipv4() { -1 } else { 0 }
                    }
                    NetworkPolicy::LanOnly | NetworkPolicy::LoopbackOnly => 0,
                    NetworkPolicy::PublicP2P => {
                        // 公网直连内轻微优先 IPv6（免 NAT），但绝不放行任何内网/Tailscale
                        if ip.is_ipv6() { -1 } else { 0 }
                    }
                };
                Some((0, bias_ms * 1_000_000))
            }
            IrohTransportAddr::Relay(..) => {
                if self.policy.allow_relays() {
                    Some((1, 0))
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

impl PathSelector for PolicyPathSelector {
    fn select(&self, ctx: &PathSelectionContext<'_>) -> PathSelection {
        const RTT_SWITCHING_MIN_NS: i128 = 5_000_000;
        let current = ctx.current();
        let mut best: Option<(PathSelectionData<'_>, (u8, i128))> = None;
        let mut current_key: Option<(u8, i128)> = None;

        for psd in ctx.paths() {
            let network_path = psd.network_path();
            let remote = network_path.remote();
            let Some((tier, bias_ns)) = self.classify_allowed(&remote) else {
                continue;
            };
            let Some(stats) = psd.stats() else {
                continue;
            };
            let key = (tier, (stats.rtt.as_nanos() as i128).saturating_add(bias_ns));
            if Some(network_path) == current && current_key.is_none_or(|c| key < c) {
                current_key = Some(key);
            }
            if best.as_ref().is_none_or(|(_, b)| key < *b) {
                best = Some((psd, key));
            }
        }

        let mut selection = PathSelection::none();
        let Some((best_psd, (best_tier, best_biased))) = best else {
            return selection;
        };
        let Some((current_tier, current_biased)) = current_key else {
            // 当前尚无选中路径，或原选中路径不被当前策略允许 -> 立即切换
            selection.set(&best_psd);
            return selection;
        };
        if current_tier != best_tier
            || best_biased.saturating_add(RTT_SWITCHING_MIN_NS) <= current_biased
        {
            selection.set(&best_psd);
        }
        selection
    }
}

/// 包装单 `iroh::Endpoint` 与本地网络策略。
pub struct NnEndpoint {
    endpoint: Endpoint,
    policy: NetworkPolicy,
    bound_addrs: Vec<SocketAddr>,
    portmapper_enabled: bool,
    decode_capabilities: CodecCapabilities,
    lan_discovery_task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for NnEndpoint {
    fn drop(&mut self) {
        if let Some(task) = self.lan_discovery_task.take() {
            task.abort();
        }
    }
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

    /// 被控端专用绑定入口：当 `udp_port == 0` 时优先使用稳定设备派生端口（冲突自动回退 `0`），
    /// 并开启 `NND1` 本地局域网/Tailscale 发现应答与 Home Relay 就绪等待。
    pub async fn bind_host(
        identity: &DeviceIdentity,
        policy: NetworkPolicy,
        udp_port: u16,
    ) -> Result<Self> {
        Self::bind_with_options(
            identity,
            policy,
            EndpointBindOptions {
                congestion: CongestionMode::Bbr3,
                udp_port,
                prefer_stable_port: udp_port == 0,
                enable_local_discovery: true,
                wait_for_relay_online: true,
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
                ..Default::default()
            },
        )
        .await
    }

    async fn bind_endpoint_inner(
        identity: &DeviceIdentity,
        policy: &NetworkPolicy,
        congestion: CongestionMode,
        effective_udp_port: u16,
        wait_for_relay_online: bool,
    ) -> Result<(Endpoint, Vec<SocketAddr>, bool)> {
        // 超低延迟高规格远控 QUIC 传输参数调优（4K144 / 500 Mbps / RD-022）：
        // - `initial_rtt = 15ms`：跳过 RFC 默认 333ms 慢启动估测；
        // - `512 KiB` 初始拥塞窗口：消除首个 400 KiB+ 4K IDR 的慢启动停顿（目标 < 45ms）；
        // - `send_window` 维持 `16 MiB`（仅作传输层字节容量约束，不以字节窗推时延上界）；
        // - `stream_receive_window = 16 MiB` / `receive_window = 32 MiB`：支撑 500 Mbps 单流与多窗口；
        // - `512 KiB` Datagram 发送/接收缓冲：防止 216 KiB × 1.25 = 270 KiB FEC 尾片本地丢弃；
        // - `5s` NAT 保活心跳：防止移动网络/CGNAT 映射静默老化断连。
        let mut qcfg = QuicTransportConfig::builder()
            .max_concurrent_uni_streams(256u32.into())
            .max_concurrent_bidi_streams(64u32.into())
            .initial_rtt(Duration::from_millis(15))
            .stream_receive_window((16u32 * 1024 * 1024).into())
            .receive_window((32u32 * 1024 * 1024).into())
            .send_window(16 * 1024 * 1024)
            .keep_alive_interval(Duration::from_secs(5))
            .datagram_receive_buffer_size(Some(512 * 1024))
            .datagram_send_buffer_size(512 * 1024);
        const VIDEO_INITIAL_CWND: u64 = 512 * 1024;
        qcfg = match congestion {
            CongestionMode::Cubic => {
                let mut cfg = CubicConfig::default();
                cfg.initial_window(VIDEO_INITIAL_CWND);
                qcfg.congestion_controller_factory(Arc::new(cfg))
            }
            CongestionMode::Bbr3 => {
                let mut cfg = Bbr3Config::default();
                cfg.initial_window(VIDEO_INITIAL_CWND);
                qcfg.congestion_controller_factory(Arc::new(cfg))
            }
        };

        let mut builder = match policy {
            NetworkPolicy::Auto | NetworkPolicy::PublicP2P => Endpoint::builder(presets::N0),
            _ => Endpoint::builder(presets::Minimal),
        }
        .secret_key(identity.secret_key())
        .alpns(vec![ALPN.to_vec()])
        .transport_config(qcfg.build())
        .path_selector(Arc::new(PolicyPathSelector::new(policy.clone())));

        let portmapper_enabled = match policy {
            NetworkPolicy::LanOnly
            | NetworkPolicy::TailnetOnly
            | NetworkPolicy::LanAndTailnet
            | NetworkPolicy::LoopbackOnly => {
                let targets = discover_bind_targets(policy)?;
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
                        .bind_addr_with_opts(
                            SocketAddr::new(target.ip, effective_udp_port),
                            opts,
                        )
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
                if effective_udp_port > 0 {
                    builder = builder
                        .clear_ip_transports()
                        .bind_addr(SocketAddr::new(
                            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                            effective_udp_port,
                        ))
                        .map_err(|e| {
                            NnError::Transport(format!(
                                "绑定固定 IPv4 UDP 端口 {} 失败: {e}",
                                effective_udp_port
                            ))
                        })?
                        .bind_addr_with_opts(
                            SocketAddr::new(
                                IpAddr::V6(Ipv6Addr::UNSPECIFIED),
                                effective_udp_port,
                            ),
                            BindOpts::default().set_is_required(false),
                        )
                        .map_err(|e| {
                            NnError::Transport(format!(
                                "绑定固定 IPv6 UDP 端口 {} 失败: {e}",
                                effective_udp_port
                            ))
                        })?;
                }
                true
            }
            NetworkPolicy::Auto | NetworkPolicy::PublicP2P => {
                // presets::N0 已自动配置全球免费 RelayMode::Default + Pkarr/DNS 加密地址发现 + UDP 打洞直连。
                // 开启 portmapper (UPnP / NAT-PMP / PCP) 自动为家用路由器开洞，拉齐并超越 Parsec 家用直连率。
                builder = builder.portmapper_config(PortmapperConfig::default());
                if effective_udp_port > 0 {
                    builder = builder
                        .clear_ip_transports()
                        .bind_addr(SocketAddr::new(
                            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                            effective_udp_port,
                        ))
                        .map_err(|e| {
                            NnError::Transport(format!(
                                "绑定固定 IPv4 UDP 端口 {} 失败: {e}",
                                effective_udp_port
                            ))
                        })?
                        .bind_addr_with_opts(
                            SocketAddr::new(
                                IpAddr::V6(Ipv6Addr::UNSPECIFIED),
                                effective_udp_port,
                            ),
                            BindOpts::default().set_is_required(false),
                        )
                        .map_err(|e| {
                            NnError::Transport(format!(
                                "绑定固定 IPv6 UDP 端口 {} 失败: {e}",
                                effective_udp_port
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

        // 被控端在启用 Relay 的策略下短暂等待最多 2.5s 完成最近 Home Relay 握手，便于票据携带中继 URL；
        // 控制端拨号时不阻塞等待，立即并发直连探测与中继协商，离线局域网毫秒级秒连。
        if wait_for_relay_online && policy.allow_relays() {
            let _ = tokio::time::timeout(Duration::from_millis(2500), endpoint.online()).await;
        }

        let bound_addrs = extract_allowed_direct_addrs(policy, &endpoint.addr());
        if bound_addrs.is_empty() && !policy.allow_relays() {
            endpoint.close().await;
            return Err(NnError::PolicyDenied(format!(
                "按策略 {} 绑定后无可用监听地址（Fail-Closed）",
                policy.name()
            )));
        }

        Ok((endpoint, bound_addrs, portmapper_enabled))
    }

    /// 构建受网络策略硬约束的单 `iroh::Endpoint`：
    /// - 自动模式 / 自建中继（`PublicP2P` / `AllowSelfHostedWan`）自动开启 UPnP / NAT-PMP / PCP `portmapper` 并支持可选固定 UDP 端口；
    /// - 私网隔离模式（`TailnetOnly` / `LanAndTailnet` / `LoopbackOnly`）强制禁用 `portmapper` 与一切外网探测（Fail-Closed）。
    pub async fn bind_with_options(
        identity: &DeviceIdentity,
        policy: NetworkPolicy,
        bind_opts: EndpointBindOptions,
    ) -> Result<Self> {
        let (endpoint, bound_addrs, portmapper_enabled) = if bind_opts.udp_port == 0
            && bind_opts.prefer_stable_port
            && !matches!(policy, NetworkPolicy::LoopbackOnly)
        {
            let stable_port = crate::policy::stable_auto_host_port(&identity.endpoint_id());
            match Self::bind_endpoint_inner(
                identity,
                &policy,
                bind_opts.congestion,
                stable_port,
                bind_opts.wait_for_relay_online,
            )
            .await
            {
                Ok(res) => res,
                Err(err) => {
                    info!(
                        stable_port,
                        error = %err,
                        "稳定自动端口不可用，回退系统随机 UDP 端口 0"
                    );
                    Self::bind_endpoint_inner(
                        identity,
                        &policy,
                        bind_opts.congestion,
                        0,
                        bind_opts.wait_for_relay_online,
                    )
                    .await?
                }
            }
        } else {
            Self::bind_endpoint_inner(
                identity,
                &policy,
                bind_opts.congestion,
                bind_opts.udp_port,
                bind_opts.wait_for_relay_online,
            )
            .await?
        };

        let lan_discovery_task = if bind_opts.enable_local_discovery {
            crate::lan_discovery::spawn_responder(
                endpoint.clone(),
                policy.clone(),
                crate::lan_discovery::NN_LAN_DISCOVERY_PORT,
            )
        } else {
            None
        };

        Ok(Self {
            endpoint,
            policy,
            bound_addrs,
            portmapper_enabled,
            decode_capabilities: CodecCapabilities::default(),
            lan_discovery_task,
        })
    }

    /// Publish only decoder profiles that the controller has actually verified.
    pub fn with_decoder(mut self, capabilities: CodecCapabilities) -> Self {
        self.decode_capabilities = capabilities;
        self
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
        let selected =
            paths.and_then(|list| list.iter().find(|p| p.is_selected).or_else(|| list.first()));
        let (active_path_kind, active_rtt_ms) = match selected {
            Some(p) if p.is_direct_ip => ("direct".to_string(), Some(p.rtt_ms)),
            Some(p) if p.is_relay => ("relay".to_string(), Some(p.rtt_ms)),
            _ => ("standby".to_string(), None),
        };
        let is_private_policy = matches!(
            self.policy,
            NetworkPolicy::LanOnly
                | NetworkPolicy::TailnetOnly
                | NetworkPolicy::LanAndTailnet
                | NetworkPolicy::LoopbackOnly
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
            NetworkPolicy::Auto | NetworkPolicy::PublicP2P => live_addr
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

    /// 读取当前 QUIC 连接全部候选路径与实际选中路径（直连 / Relay + 实时 RTT 与最大带宽估算）。
    pub fn inspect_paths(conn: &Connection) -> Vec<PathSnapshot> {
        const DEFAULT_DIRECT_CAP_BPS: u64 = 500_000_000;
        let relay_cap_bps = u64::from(host_video::RELAY_HARD_CAP_BPS);
        conn.paths()
            .iter()
            .map(|p| {
                let remote_addr = match p.remote_addr() {
                    TransportAddr::Ip(sock) => format!("ip:{sock}"),
                    TransportAddr::Relay(url) => format!("relay:{url}"),
                    other => format!("{other:?}"),
                };
                let ps = p.stats();
                let rtt_ms = ps.rtt.as_secs_f64() * 1000.0;
                let protocol_cap_bps = if p.is_relay() {
                    relay_cap_bps
                } else {
                    DEFAULT_DIRECT_CAP_BPS
                };
                let max_bandwidth_bps = estimate_path_max_bandwidth_bps(
                    ps.bandwidth_estimate,
                    ps.cwnd,
                    rtt_ms,
                    0,
                    protocol_cap_bps,
                );
                PathSnapshot {
                    remote_addr,
                    is_selected: p.is_selected(),
                    is_direct_ip: p.is_ip(),
                    is_relay: p.is_relay(),
                    rtt_ms,
                    rx_bps: 0,
                    tx_bps: 0,
                    peak_bps: 0,
                    max_bandwidth_bps,
                    protocol_cap_bps,
                    cwnd_bytes: ps.cwnd,
                    loss_pct: 0.0,
                    is_probed_candidate: false,
                    host_bbr_bandwidth_bps: 0,
                    queue_delay_ms: 0.0,
                    bandwidth_measured: false,
                    is_low_bandwidth_trap: false,
                }
            })
            .collect()
    }

    pub async fn close(mut self) {
        if let Some(task) = self.lan_discovery_task.take() {
            task.abort();
        }
        self.endpoint.close().await;
    }
}

/// 目标显示器实时动态范围与参考白状态（由平台 `HostHooks` 实时查询）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TargetDisplayState {
    pub hdr_active: bool,
    pub sdr_white_nits: u16,
    pub max_luminance_nits: u16,
}

/// 原生平台宿主回调（由 macOS Swift / Windows 原生壳实现）。
pub trait HostHooks: Send + Sync {
    /// Only adapters which confirm actual encoder startup may advertise minor >= 1.
    fn verifies_video_profile(&self) -> bool {
        false
    }
    /// 查询目标显示器当前是否开启系统 HDR 及参考白点（默认返回 SDR）。
    fn query_target_display_state(&self, _scope: ShareScope) -> TargetDisplayState {
        TargetDisplayState::default()
    }
    fn prepare_capture(&self, _spec: &CaptureSpec) -> Result<()> {
        Ok(())
    }
    // Called after all slow preparation. The platform can hold its ready-frame locks
    // across this small, synchronous routing transaction to fence late invalidation.
    fn commit_prepared(
        &self,
        _specs: &[CaptureSpec],
        commit: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        commit()
    }
    fn cancel_prepared_capture(&self, _id: u64) {}
    fn activate_capture(&self, spec: &CaptureSpec) {
        self.on_subscribe(spec.id, spec.scope, &spec.profile);
    }
    fn on_target_bitrate(&self, _id: u64, bitrate: u32, fec: u8) {
        self.on_bitrate_target(bitrate, fec);
    }
    fn on_subscribe(
        &self,
        _window_epoch: u64,
        _scope: ShareScope,
        _profile: &NegotiatedVideoProfile,
    ) {
    }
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
    video: VideoPeer,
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

        let dt = now
            .saturating_duration_since(self.prev_sample.0)
            .as_secs_f64();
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
        let sel = paths
            .iter()
            .find(|p| p.is_selected)
            .or_else(|| paths.first());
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
    video_tx: VideoPublisher,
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
        let video_tx = VideoPublisher::default();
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

    pub fn has_active_sessions(&self) -> bool {
        !self.active_sessions.is_empty()
    }

    /// 返回当前所有实时连入本机的控制端会话列表（按连入时间升序），自动刷新每条连接的实时网速、延迟与路径。
    pub fn active_sessions_snapshot(&mut self) -> Vec<ActiveSessionInfo> {
        let mut out: Vec<ActiveSessionInfo> = self
            .active_sessions
            .values_mut()
            .filter(|s| s.conn.close_reason().is_none())
            .map(|s| s.snapshot())
            .collect();
        out.sort_by_key(|s| s.session_id);
        out
    }

    /// 主动踢断指定 `session_id` 的在线控制端连接（不吊销长期信任，仅断开当前会话）。
    pub fn disconnect_session(&mut self, session_id: u64) -> bool {
        if let Some(sess) = self.active_sessions.get(&session_id) {
            sess.conn.close(0u32.into(), b"host_disconnected");
            let retired = self.stop_routes(session_id);
            let keys = self.authority.revoke_session(session_id);
            if let Some(h) = self.hooks.clone() {
                if !keys.is_empty() {
                    h.on_release_keys(&keys);
                }
                for id in retired {
                    h.on_unsubscribe(id);
                }
            }
            true
        } else {
            false
        }
    }

    /// 回收底层 QUIC 连接已断开但异步清理任务尚未收尾的僵死会话，避免重连控制端被旧会话输入租约锁死。
    pub(super) fn prune_closed_sessions(
        &mut self,
    ) -> (Vec<u32>, Vec<u64>, Option<Arc<dyn HostHooks>>) {
        let closed_sids: Vec<u64> = self
            .active_sessions
            .iter()
            .filter_map(|(&sid, live)| live.conn.close_reason().is_some().then_some(sid))
            .collect();
        if closed_sids.is_empty() {
            return (Vec::new(), Vec::new(), None);
        }
        let mut released_keys = Vec::new();
        let mut retired_targets = Vec::new();
        for sid in closed_sids {
            retired_targets.extend(self.stop_routes(sid));
            self.active_sessions.remove(&sid);
            released_keys.extend(self.authority.revoke_session(sid));
        }
        released_keys.sort_unstable();
        released_keys.dedup();
        (released_keys, retired_targets, self.hooks.clone())
    }

    fn register_live_session(
        &mut self,
        peer_id: EndpointId,
        client_label: String,
        video: VideoPeer,
        conn: Connection,
        active_streams: Arc<AtomicU32>,
    ) -> (u64, ActiveSessionInfo) {
        let sid = self.next_session_id;
        self.next_session_id = self.next_session_id.saturating_add(1);
        let st = conn.stats();
        let read_only = !video.granted.contains(PermissionMask::INPUT);
        let mut live = LiveHostSession {
            video,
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

    /// 采集线程只向当前目标的有效订阅分发。每订阅有独立容量与写入任务。
    pub fn video_sender(&self) -> VideoPublisher {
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
        self.video_tx.send(au)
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
        self.push_tx
            .send(ControlMsg::CursorShape(update))
            .unwrap_or(0)
    }
}

/// 兼容旧调用的稳定范围索引。不能作为订阅凭证或采集代次。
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
pub async fn handle_host_connection(conn: Connection, state: Arc<Mutex<HostState>>) -> Result<()> {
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
    let (client_label, client_caps, client_minor) = match read_control_msg(&mut recv).await? {
        ControlMsg::Hello {
            major,
            minor,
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
            (client_label, capabilities, minor)
        }
        other => {
            return Err(NnError::Protocol(format!("期望 Hello，收到 {other:?}")));
        }
    };

    let (session_epoch, host_caps, host_minor) = {
        let guard = state.lock().await;
        let minor = if guard
            .hooks
            .as_ref()
            .is_some_and(|h| h.verifies_video_profile())
        {
            PROTOCOL_MINOR
        } else {
            0
        };
        (
            guard.authority.session_epoch(),
            guard.host_capabilities.clone(),
            minor,
        )
    };

    write_control_msg(
        &mut send,
        &ControlMsg::HelloAck {
            major: PROTOCOL_MAJOR,
            minor: host_minor,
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
    let peer_minor = client_minor.min(host_minor);
    let (color_tx, mut color_rx) = tokio::sync::mpsc::unbounded_channel::<ControlMsg>();
    let feedback_tx = color_tx.clone();
    let video = VideoPeer::new(
        peer_id,
        granted_permissions,
        client_caps,
        peer_minor,
        host_caps.max_fps,
        color_tx,
    );
    let load = video.load.clone();
    let (live_session_id, initial_session_info, connect_hooks) = {
        let mut guard = state.lock().await;
        let (sid, info) = guard.register_live_session(
            peer_id,
            client_label.clone(),
            video,
            conn.clone(),
            Arc::clone(&session_active_streams),
        );
        (sid, info, guard.hooks.clone())
    };
    if let Some(h) = &connect_hooks {
        h.on_session_connected(&initial_session_info);
    }

    let mut lifetime =
        SessionLifetime::new(state.clone(), live_session_id, conn.clone(), connect_hooks);
    let (mut audio_rx, mut push_rx, downloads_dir) = {
        let guard = state.lock().await;
        (
            guard.audio_tx.subscribe(),
            guard.push_tx.subscribe(),
            guard.downloads_dir.clone(),
        )
    };

    // 2.55 Trendline ABR + BBR3 实时码率与弱网 FEC 闭环控制（每 250ms 采样选中路径 RTT/丢包/带宽估算）
    let conn_abr = conn.clone();
    let state_abr = Arc::clone(&state);
    let abr_task = tokio::spawn(async move {
        let mut abr = AbrController::default();
        let mut last_user_cap = u32::MAX;
        let mut last_auto_ceiling = 0u32;
        let mut ticker = tokio::time::interval(Duration::from_millis(250));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut prev_sent = 0u64;
        let mut prev_lost = 0u64;
        let mut prev_cong = 0u64;
        let mut prev_tx_bytes = conn_abr.stats().udp_tx.bytes;
        let mut prev_fb_ts = Instant::now();
        let mut min_rtt_seen_ms: f64 = f64::MAX;
        let mut fb_ticks: u32 = 0;
        let mut fb_media_bytes: u64 = 0;
        let mut recent_cong_or_backlog = false;
        loop {
            ticker.tick().await;
            fb_ticks = fb_ticks.wrapping_add(1);
            let sample = {
                let paths = conn_abr.paths();
                paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next())
                    .map(|p| (p.is_relay(), p.stats()))
            };
            let is_relay_now = sample.as_ref().is_some_and(|s| s.0);
            let limits = {
                let mut guard = state_abr.lock().await;
                guard.release_expired_keys();
                if !guard.still_authorized(live_session_id) {
                    conn_abr.close(0u32.into(), b"permission_changed");
                    return;
                }
                guard.connection_bitrate_limits(live_session_id, is_relay_now)
            };
            if let Some((user_cap, auto_ceiling)) = limits {
                if user_cap != last_user_cap {
                    last_user_cap = user_cap;
                    last_auto_ceiling = auto_ceiling;
                    let applied = if user_cap > 0 {
                        abr.set_max_bitrate_bps(user_cap)
                    } else {
                        abr.set_auto_ceiling_bps(auto_ceiling)
                    };
                    apply_bitrate(
                        &state_abr,
                        live_session_id,
                        applied,
                        abr.fec_redundancy_pct(),
                        is_relay_now,
                    )
                    .await;
                } else if user_cap == 0 && auto_ceiling != last_auto_ceiling {
                    // 自动档订阅增减或热切后仅重算天花板，绝不触发手动 75% 跳升（RD-023）
                    last_auto_ceiling = auto_ceiling;
                    let applied = abr.set_auto_ceiling_bps(auto_ceiling);
                    apply_bitrate(
                        &state_abr,
                        live_session_id,
                        applied,
                        abr.fec_redundancy_pct(),
                        is_relay_now,
                    )
                    .await;
                }
            }
            let Some((is_relay, st)) = sample else {
                continue;
            };
            let rtt_ms = st.rtt.as_secs_f64() * 1000.0;
            if rtt_ms > 0.05 && rtt_ms < min_rtt_seen_ms {
                min_rtt_seen_ms = rtt_ms;
            }
            let delta_sent = st.sent_packets.saturating_sub(prev_sent);
            let delta_lost = st.lost_packets.saturating_sub(prev_lost);
            let delta_quic_cong = st.congestion_events.saturating_sub(prev_cong) as u32;
            prev_sent = st.sent_packets;
            prev_lost = st.lost_packets;
            prev_cong = st.congestion_events;

            let app_cong = load.congestion.swap(0, Ordering::Relaxed);
            load.srtt_us
                .store(st.rtt.as_micros() as u64, Ordering::Relaxed);
            let content = load.content_bytes.swap(0, Ordering::Relaxed);
            let keys = load.key_bytes.swap(0, Ordering::Relaxed);
            let fec_data_copy = load.fec_data_copy_bytes.swap(0, Ordering::Relaxed);
            let repair = load.repair_bytes.swap(0, Ordering::Relaxed);
            let total_fec_bytes = fec_data_copy.saturating_add(repair);
            let tick_media_bytes = content.saturating_add(keys).saturating_add(total_fec_bytes);
            fb_media_bytes = fb_media_bytes.saturating_add(tick_media_bytes);
            if tick_media_bytes > 0 {
                nn_video_trace::record(
                    nn_video_trace::Stage::Budget,
                    live_session_id,
                    keys,
                    total_fec_bytes,
                    content,
                    u64::from(abr.current_bitrate_bps()),
                );
            }
            let backlog = state_abr.lock().await.has_backlog(live_session_id);
            let loss_ratio = if delta_sent >= 10 {
                (delta_lost as f32 / delta_sent as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            if backlog || delta_quic_cong > 0 || app_cong > 0 || loss_ratio >= 0.01 {
                recent_cong_or_backlog = true;
            }

            // 每 1.5s 向 peer_minor >= 3 控制端回传 Host 发送侧真实 BBRv3 带宽与排队延迟
            if peer_minor >= 3 && fb_ticks.is_multiple_of(6) {
                let now_fb = Instant::now();
                let cur_tx_bytes = conn_abr.stats().udp_tx.bytes;
                let dt_fb = now_fb.saturating_duration_since(prev_fb_ts).as_secs_f64();
                let tx_bps = if dt_fb >= 0.25 {
                    ((cur_tx_bytes.saturating_sub(prev_tx_bytes) as f64) * 8.0 / dt_fb) as u64
                } else {
                    0
                };
                prev_tx_bytes = cur_tx_bytes;
                prev_fb_ts = now_fb;
                let base_min_rtt = if min_rtt_seen_ms.is_finite() && min_rtt_seen_ms < f64::MAX {
                    min_rtt_seen_ms
                } else {
                    rtt_ms
                };
                let queue_delay_ms = (rtt_ms - base_min_rtt).max(0.0);
                // 仅当存在真实视频发送负载（>= 8 Mbps，或 1.5s 内媒体负载 >= 512 KiB 且触发拥塞/积压/排队膨胀）时，
                // 才认为 BBR 采样非空闲受限；彻底杜绝静置桌面或建连初期探测丢包导致的低带宽误报。
                let has_meaningful_load = tx_bps >= 8_000_000
                    || (fb_media_bytes >= 512 * 1024
                        && (recent_cong_or_backlog || queue_delay_ms >= 8.0));
                let app_limited = !has_meaningful_load;
                fb_media_bytes = 0;
                recent_cong_or_backlog = false;
                let _ = feedback_tx.send(ControlMsg::HostPathFeedback {
                    is_relay,
                    bbr_bandwidth_bps: st.bandwidth_estimate,
                    tx_bps,
                    abr_target_bps: abr.current_bitrate_bps(),
                    rtt_ms: rtt_ms as f32,
                    min_rtt_ms: base_min_rtt as f32,
                    loss_pct: (loss_ratio * 100.0).clamp(0.0, 100.0),
                    app_limited,
                });
            }

            if content == 0 && app_cong == 0 && delta_quic_cong == 0 && delta_lost == 0 {
                continue;
            }

            // 严守 RD-023 不变量：observe_video 仅以 content_bytes 判定静止桌面 app_limited
            let decision = abr.observe_video(
                AbrObservation {
                    rtt_ms: st.rtt.as_secs_f64() * 1000.0,
                    congestion_events: delta_quic_cong.saturating_add(app_cong),
                    loss_ratio,
                    is_relay,
                    bbr_bandwidth_bps: st.bandwidth_estimate,
                },
                Instant::now(),
                content,
                backlog,
            );
            if decision.should_apply {
                let reason = match decision.reason {
                    crate::AbrReason::Initial => 0,
                    crate::AbrReason::CongestionBackoff => 1,
                    crate::AbrReason::QueueDelayHigh => 2,
                    crate::AbrReason::SteadyRampUp => 3,
                    crate::AbrReason::Stable => 4,
                };
                nn_video_trace::record(
                    nn_video_trace::Stage::Decision,
                    live_session_id,
                    reason,
                    u64::from(decision.fec_redundancy_pct),
                    st.rtt.as_micros() as u64,
                    u64::from(decision.target_bitrate_bps),
                );
                load.fec
                    .store(decision.fec_redundancy_pct, Ordering::Relaxed);
                apply_bitrate(
                    &state_abr,
                    live_session_id,
                    decision.target_bitrate_bps,
                    decision.fec_redundancy_pct,
                    is_relay,
                )
                .await;
            }
        }
    });

    // 2.6 独立 Host→Controller 单向事件推送流（光标、剪贴板广播 + 按连接门控的 VideoColorState），与主 RPC 控制流零冲突
    let conn_push = conn.clone();
    let push_perms = granted_permissions;
    let push_pump = tokio::spawn(async move {
        let mut push_stream: Option<iroh::endpoint::SendStream> = None;
        loop {
            let msg = tokio::select! {
                res = push_rx.recv() => match res {
                    Ok(m) => {
                        // 严禁任何 VideoColorState 经全局广播渠道泄漏给老端或无权连接
                        if matches!(m, ControlMsg::VideoColorState { .. }) {
                            continue;
                        }
                        if matches!(m, ControlMsg::ClipboardInline { .. })
                            && !push_perms.contains(PermissionMask::CLIPBOARD_READ)
                        {
                            continue;
                        }
                        m
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
                opt = color_rx.recv() => match opt {
                    Some(m) => {
                        let min_minor = match m {
                            ControlMsg::HostPathFeedback { .. } => 3,
                            _ => 2,
                        };
                        if peer_minor < min_minor {
                            continue;
                        }
                        m
                    }
                    None => break,
                }
            };
            if push_stream.is_none() {
                let Ok(mut s) = conn_push.open_uni().await else {
                    break;
                };
                let _ = s.set_priority(STREAM_PRIORITY_CONTROL);
                if write_stream_kind(&mut s, StreamKind::Control)
                    .await
                    .is_err()
                {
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
        let mut last_warn: Option<Instant> = None;
        while let Ok(bytes) = conn_dg.read_datagram().await {
            let Ok(pkt) = FastInputPacket::decode_bytes(&bytes) else {
                continue;
            };
            if pkt.input_seq <= last_seq {
                continue;
            }
            last_seq = pkt.input_seq;
            if let Err(e) = state_dg.lock().await.deliver_input(
                live_session_id,
                EpochStamp {
                    session_epoch: pkt.session_epoch,
                    window_epoch: pkt.window_epoch,
                    geometry_epoch: pkt.geometry_epoch,
                },
                &pkt.action,
            ) {
                let now = Instant::now();
                if last_warn.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(2)) {
                    last_warn = Some(now);
                    warn!(
                        %peer_id,
                        window_epoch = pkt.window_epoch,
                        geometry_epoch = pkt.geometry_epoch,
                        error = %e,
                        "Datagram 快速输入被拒绝"
                    );
                }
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
                        let mut last_move_warn: Option<Instant> = None;
                        while let Ok(Some(pkt)) = read_fast_input(&mut uni).await {
                            if let Err(e) = st.lock().await.deliver_input(
                                live_session_id,
                                EpochStamp {
                                    session_epoch: pkt.session_epoch,
                                    window_epoch: pkt.window_epoch,
                                    geometry_epoch: pkt.geometry_epoch,
                                },
                                &pkt.action,
                            ) {
                                if matches!(pkt.action, InputAction::MouseMove { .. }) {
                                    let now = Instant::now();
                                    if last_move_warn.is_none_or(|t| {
                                        now.duration_since(t) >= Duration::from_secs(2)
                                    }) {
                                        last_move_warn = Some(now);
                                        warn!(
                                            %peer_id,
                                            window_epoch = pkt.window_epoch,
                                            geometry_epoch = pkt.geometry_epoch,
                                            error = %e,
                                            "输入流鼠标移动被拒绝"
                                        );
                                    }
                                } else {
                                    warn!(
                                        %peer_id,
                                        window_epoch = pkt.window_epoch,
                                        geometry_epoch = pkt.geometry_epoch,
                                        action = ?pkt.action,
                                        error = %e,
                                        "输入流点击/键盘事件被拒绝"
                                    );
                                }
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

    lifetime.tasks = vec![
        abr_task,
        push_pump,
        audio_pump,
        dg_input_task,
        uni_input_task,
    ];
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
                let (result, pruned_keys, pruned_targets, pruned_hooks) = {
                    let mut guard = state.lock().await;
                    let ttl = Duration::from_millis(ttl_ms.clamp(500, 30_000));
                    let (pk, pt, ph) = guard.prune_closed_sessions();
                    guard.release_expired_keys();
                    let res = guard.authority.acquire_for_session(
                        live_session_id,
                        peer_id,
                        granted_permissions,
                        req_epoch,
                        ttl,
                        Instant::now(),
                    );
                    (res, pk, pt, ph)
                };
                if let Some(h) = pruned_hooks {
                    if !pruned_keys.is_empty() {
                        h.on_release_keys(&pruned_keys);
                    }
                    for id in pruned_targets {
                        h.on_unsubscribe(id);
                    }
                }
                match result {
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
                        warn!(%peer_id, error = %e, "拒绝输入租约申请");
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
                let res = state.lock().await.deliver_input(
                    live_session_id,
                    EpochStamp {
                        session_epoch: req_epoch,
                        window_epoch,
                        geometry_epoch,
                    },
                    &kind,
                );
                let (accepted, reason) = match res {
                    Ok(()) => (true, None),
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
                    if granted_permissions.contains(PermissionMask::VIEW) {
                        guard.windows.clone()
                    } else {
                        Vec::new()
                    }
                };
                write_control_msg(&mut send, &ControlMsg::WindowListSnapshot { windows }).await?;
            }
            ControlMsg::SubscribeTarget {
                scope,
                preferred_codec,
            } => {
                match host_video::subscribe(&state, live_session_id, scope, preferred_codec).await {
                    Ok((w_epoch, g_epoch, profile)) => {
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
                let retired = state.lock().await.detach(live_session_id, window_epoch);
                if let (Some(id), Some(h)) = (retired, lifetime.hooks.as_ref()) {
                    h.on_unsubscribe(id);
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
                    let routed = state.lock().await.route(
                        live_session_id,
                        window_epoch,
                        PermissionMask::WINDOW_MANAGE,
                    );
                    let Ok((target, g_epoch)) = routed else {
                        write_control_msg(
                            &mut send,
                            &ControlMsg::Error {
                                message: "窗口未订阅".into(),
                            },
                        )
                        .await?;
                        continue;
                    };
                    if let Some(h) = lifetime.hooks.as_ref() {
                        h.on_resize(target, logical_width, logical_height);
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
                let (accepted, applied, targets) =
                    host_video::preferences(&state, live_session_id, prefs).await;
                write_control_msg(
                    &mut send,
                    &ControlMsg::StreamPreferencesAck {
                        accepted,
                        applied,
                        targets,
                    },
                )
                .await?;
            }
            ControlMsg::RequestKeyFrame {
                window_epoch,
                failed_codec_config_gen,
                failed_codec,
                ..
            } => {
                if let (Some(gen), Some(codec)) = (failed_codec_config_gen, failed_codec) {
                    if peer_minor >= 2 {
                        if let Err(err) = host_video::handle_decode_failure(
                            &state,
                            live_session_id,
                            window_epoch,
                            gen,
                            codec,
                        )
                        .await
                        {
                            let _ = write_control_msg(
                                &mut send,
                                &ControlMsg::Error {
                                    message: err.to_string(),
                                },
                            )
                            .await;
                        }
                        continue;
                    }
                }
                state.lock().await.ask_idr(live_session_id, window_epoch);
            }
            ControlMsg::StartVideoBench {
                window_count,
                segments_per_window,
                frames_per_segment,
                frame_payload_bytes,
                inject_stale_reset,
            } => {
                if !granted_permissions.contains(PermissionMask::VIEW) {
                    write_control_msg(
                        &mut send,
                        &ControlMsg::VideoBenchAck {
                            accepted: false,
                            total_segments_planned: 0,
                        },
                    )
                    .await?;
                    continue;
                }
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
                                let abort_after =
                                    if inject_stale_reset && w == 1 && seg_idx == 1 && frm_n >= 3 {
                                        Some(2)
                                    } else {
                                        None
                                    };
                                let _ = send_closed_gop_segment(&c, &header, &frames, abort_after)
                                    .await;
                            }
                        }));
                    }
                    for h in handles {
                        let _ = h.await;
                    }
                });
            }
            ControlMsg::BandwidthProbeRequest {
                probe_id,
                target_bytes,
                duration_ms,
            } => {
                if !granted_permissions.contains(PermissionMask::VIEW) {
                    write_control_msg(
                        &mut send,
                        &ControlMsg::BandwidthProbeAck {
                            probe_id,
                            accepted: false,
                            planned_bytes: 0,
                        },
                    )
                    .await?;
                    continue;
                }
                let planned_bytes = target_bytes.clamp(64 * 1024, 16 * 1024 * 1024);
                let max_dur = Duration::from_millis(u64::from(duration_ms.clamp(80, 1200)));
                write_control_msg(
                    &mut send,
                    &ControlMsg::BandwidthProbeAck {
                        probe_id,
                        accepted: true,
                        planned_bytes,
                    },
                )
                .await?;

                let conn_probe = conn.clone();
                tokio::spawn(async move {
                    let Ok(mut s) = conn_probe.open_uni().await else {
                        return;
                    };
                    let _ = s.set_priority(-20);
                    if write_stream_kind(&mut s, StreamKind::BandwidthProbe)
                        .await
                        .is_err()
                    {
                        return;
                    }
                    if s.write_all(&probe_id.to_be_bytes()).await.is_err() {
                        return;
                    }
                    static PROBE_CHUNK: std::sync::OnceLock<[u8; 32 * 1024]> =
                        std::sync::OnceLock::new();
                    let chunk = PROBE_CHUNK.get_or_init(|| {
                        let mut buf = [0u8; 32 * 1024];
                        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
                        for b in &mut buf {
                            x ^= x << 13;
                            x ^= x >> 7;
                            x ^= x << 17;
                            *b = (x & 0xFF) as u8;
                        }
                        buf
                    });
                    let deadline = Instant::now() + max_dur;
                    let mut remaining = planned_bytes as usize;
                    while remaining > 0 && Instant::now() < deadline {
                        let n = remaining.min(chunk.len());
                        if s.write_all(&chunk[..n]).await.is_err() {
                            return;
                        }
                        remaining -= n;
                    }
                    let _ = s.finish();
                });
            }
            other => {
                warn!(%peer_id, ?other, "收到暂未处理的控制消息");
            }
        }
    }

    lifetime.finish().await;
    Ok(())
}

async fn apply_bitrate(
    state: &Arc<Mutex<HostState>>,
    sid: u64,
    rate: u32,
    fec: u8,
    is_relay: bool,
) {
    let (hooks, budgets) = {
        let st = state.lock().await;
        (st.hooks.clone(), st.budgets(sid, rate, is_relay, fec))
    };
    if let Some(h) = hooks {
        for (id, bps) in budgets {
            h.on_target_bitrate(id, bps, fec);
        }
    }
}

/// All exits, including a failed RPC write or an aborted task, revoke only this connection.
struct SessionLifetime {
    state: Arc<Mutex<HostState>>,
    sid: u64,
    conn: Connection,
    hooks: Option<Arc<dyn HostHooks>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl SessionLifetime {
    fn new(
        state: Arc<Mutex<HostState>>,
        sid: u64,
        conn: Connection,
        hooks: Option<Arc<dyn HostHooks>>,
    ) -> Self {
        Self {
            state,
            sid,
            conn,
            hooks,
            tasks: Vec::new(),
        }
    }

    fn stop(&mut self) {
        self.conn.close(0u32.into(), b"session_ended");
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }

    async fn finish(&mut self) {
        self.stop();
        Self::cleanup(&self.state, self.sid).await;
        self.sid = 0;
    }

    async fn cleanup(state: &Arc<Mutex<HostState>>, sid: u64) {
        let (retired, keys, hooks, last) = {
            let mut st = state.lock().await;
            let retired = st.stop_routes(sid);
            if st.active_sessions.remove(&sid).is_none() {
                return;
            }
            (
                retired,
                st.authority.revoke_session(sid),
                st.hooks.clone(),
                st.active_sessions.is_empty(),
            )
        };
        if let Some(h) = hooks {
            if !keys.is_empty() {
                h.on_release_keys(&keys);
            }
            for id in retired {
                h.on_unsubscribe(id);
            }
            if last {
                h.on_session_disconnected();
            }
        }
    }
}

impl Drop for SessionLifetime {
    fn drop(&mut self) {
        if self.sid == 0 {
            return;
        }
        self.stop();
        let sid = self.sid;
        let state = self.state.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move { Self::cleanup(&state, sid).await });
        }
    }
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

struct PathSampleWindow {
    ts: Instant,
    rx_bytes: u64,
    tx_bytes: u64,
    sent_pkts: u64,
    lost_pkts: u64,
    last_rx_bps: u64,
    last_tx_bps: u64,
    peak_bps: u64,
    last_loss_pct: f32,
}

fn estimate_path_max_bandwidth_bps(
    bbr_bandwidth_bps: Option<u64>,
    cwnd_bytes: u64,
    rtt_ms: f64,
    peak_bps: u64,
    protocol_cap_bps: u64,
) -> u64 {
    let bdp_bps = if cwnd_bytes > 0 && rtt_ms > 0.05 {
        (((cwnd_bytes as f64) * 8.0) / (rtt_ms / 1000.0)) as u64
    } else {
        0
    };
    let raw = match bbr_bandwidth_bps {
        Some(bbr) if bbr > 0 => bbr.max(peak_bps),
        _ if bdp_bps > 0 => bdp_bps.max(peak_bps),
        _ => peak_bps.max(protocol_cap_bps),
    };
    raw.min(protocol_cap_bps)
}

#[derive(Debug, Clone, Default)]
struct HostPathFeedbackState {
    updated_at: Option<Instant>,
    is_relay: bool,
    bbr_bandwidth_bps: Option<u64>,
    tx_bps: u64,
    rtt_ms: f64,
    min_rtt_ms: f64,
    loss_pct: f32,
    app_limited: bool,
}

/// 已认证的控制端会话句柄。
pub struct ControllerSession {
    pub conn: Connection,
    pub session_epoch: u64,
    pub granted_permissions: PermissionMask,
    send: iroh::endpoint::SendStream,
    recv: iroh::endpoint::RecvStream,
    telemetry_prev: std::sync::Mutex<TelemetryWindow>,
    path_samples: std::sync::Mutex<HashMap<String, PathSampleWindow>>,
    host_feedback: std::sync::Mutex<HostPathFeedbackState>,
    subscriptions: crate::video_receive::Subscriptions,
    negotiated_limit: u32,
    decoder: CodecCapabilities,
    pub peer_minor: u16,
    pub verifies_video_profile: bool,
    pub peer_video_capabilities: CodecCapabilities,
    pub last_preference_accepted: Option<bool>,
    discovered_direct_addrs: Vec<SocketAddr>,
    local_probe_rtts: Vec<(SocketAddr, f64)>,
}

impl Drop for ControllerSession {
    fn drop(&mut self) {
        self.subscriptions.clear();
    }
}

impl ControllerSession {
    pub fn video_receiver(
        &self,
        sink: impl Fn(&EncodedAccessUnit) -> bool + Send + Sync + 'static,
    ) -> crate::VideoReceiver {
        crate::VideoReceiver::new(self.subscriptions.clone(), sink)
    }

    /// Negotiated cap, applied strategy, geometry and most recently invalidated segment.
    pub fn video_status(&self, epoch: u64) -> Option<(u32, u32, u64, Option<u64>)> {
        let (fps, geom, broken) = self.subscriptions.status(epoch)?;
        Some((self.negotiated_limit, fps, geom, broken))
    }

    pub fn video_color_snapshot(&self, epoch: u64) -> Option<crate::video_receive::LaneColorSnapshot> {
        self.subscriptions.color_snapshot(epoch)
    }

    pub fn apply_video_color_state(
        &self,
        window_epoch: u64,
        codec_config_gen: u32,
        color_space: VideoColorSpace,
        max_luminance_nits: u16,
        sdr_white_nits: u16,
    ) {
        self.subscriptions.apply_color_state(
            window_epoch,
            codec_config_gen,
            color_space,
            max_luminance_nits,
            sdr_white_nits,
        );
    }

    pub fn stop_video(&self) {
        self.subscriptions.clear();
    }

    /// 返回当前会话已观测到的有效直连 IP 地址（当前选中路径最前，其次其他直连路径与本地发现结果）。
    pub fn observed_direct_addrs(&self) -> Vec<SocketAddr> {
        let mut out = Vec::new();
        let mut fallback = Vec::new();
        for p in self.conn.paths().iter() {
            if let TransportAddr::Ip(sock) = p.remote_addr() {
                if p.is_selected() {
                    if !out.contains(sock) {
                        out.push(*sock);
                    }
                } else if !fallback.contains(sock) {
                    fallback.push(*sock);
                }
            }
        }
        for sock in fallback.into_iter().chain(self.discovered_direct_addrs.iter().copied()) {
            if !out.contains(&sock) {
                out.push(sock);
            }
        }
        out
    }

    /// 返回当前会话观测到的 Relay URL 列表。
    pub fn observed_relay_urls(&self) -> Vec<String> {
        let mut out = Vec::new();
        for p in self.conn.paths().iter() {
            if let TransportAddr::Relay(url) = p.remote_addr() {
                let s = url.to_string();
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        }
        out
    }

    /// 通过一次性配对票据连接 Host（严格按本地网络策略过滤候选，票据不可放宽策略）。
    pub async fn connect_with_ticket(
        endpoint: &NnEndpoint,
        ticket: &PairingTicket,
        client_label: impl Into<String>,
        requested_permissions: PermissionMask,
    ) -> Result<Self> {
        let host_id = ticket.host_endpoint_id()?;
        let probed = crate::lan_discovery::probe_local_peer_with_rtt(
            host_id,
            &ticket.direct_addrs,
            endpoint.policy(),
            crate::lan_discovery::NN_LAN_DISCOVERY_PORT,
            Duration::from_millis(220),
        )
        .await;
        let mut raw_addr = EndpointAddr::new(host_id);
        for sock in &probed.addrs {
            raw_addr = raw_addr.with_ip_addr(*sock);
        }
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
            endpoint.decode_capabilities.clone(),
            probed.addrs,
            probed.measured_rtts,
        )
        .await
    }

    /// 通过持久化 `EndpointId` 重连已配对 Host（无需 9 位码或新票据）。
    /// 在局域网/Tailscale 可达时优先执行本地发现（2–5ms 命中，最高 220ms），自动获知对端最新端口与局域网 IP。
    pub async fn connect_persisted(
        endpoint: &NnEndpoint,
        target: &EndpointAddr,
        client_label: impl Into<String>,
        requested_permissions: PermissionMask,
    ) -> Result<Self> {
        let cached_ips: Vec<SocketAddr> = target.ip_addrs().copied().collect();
        let probed = crate::lan_discovery::probe_local_peer_with_rtt(
            target.id,
            &cached_ips,
            endpoint.policy(),
            crate::lan_discovery::NN_LAN_DISCOVERY_PORT,
            Duration::from_millis(220),
        )
        .await;
        let mut enriched = target.clone();
        for sock in &probed.addrs {
            enriched = enriched.with_ip_addr(*sock);
        }
        let filtered = endpoint.policy().filter_endpoint_addr(&enriched)?;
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
            endpoint.decode_capabilities.clone(),
            probed.addrs,
            probed.measured_rtts,
        )
        .await
    }

    async fn handshake(
        conn: Connection,
        client_label: String,
        mode: AuthMode,
        requested_permissions: PermissionMask,
        capabilities: CodecCapabilities,
        discovered_direct_addrs: Vec<SocketAddr>,
        local_probe_rtts: Vec<(SocketAddr, f64)>,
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
                capabilities: capabilities.clone(),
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

        let (session_epoch, peer_video_capabilities, peer_minor) =
            match read_control_msg(&mut recv).await? {
                ControlMsg::HelloAck {
                    session_epoch,
                    capabilities,
                    minor,
                    major: PROTOCOL_MAJOR,
                    ..
                } => (session_epoch, capabilities, minor.min(PROTOCOL_MINOR)),
                ControlMsg::Error { message } => return Err(NnError::Protocol(message)),
                other => return Err(NnError::Protocol(format!("期望 HelloAck，收到 {other:?}"))),
            };
        let verifies_video_profile = peer_minor >= 1;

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
            subscriptions: Default::default(),
            negotiated_limit: capabilities
                .max_fps
                .min(peer_video_capabilities.max_fps)
                .min(host_video::minor_fps_cap(peer_minor)),
            decoder: capabilities,
            peer_minor,
            peer_video_capabilities,
            verifies_video_profile,
            last_preference_accepted: None,
            discovered_direct_addrs,
            local_probe_rtts,
            path_samples: std::sync::Mutex::new(HashMap::new()),
            host_feedback: std::sync::Mutex::new(HostPathFeedbackState::default()),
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
            other => Err(NnError::Protocol(format!(
                "期望 InputLeaseAck，收到 {other:?}"
            ))),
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
            } => {
                let supports = |caps: &CodecCapabilities| {
                    caps.supports_codec(profile.codec)
                        && profile.max_width <= caps.max_width
                        && profile.max_height <= caps.max_height
                };
                let preferred_ok = preferred_codec != Some(VideoCodec::H264_8Bit)
                    || profile.codec == VideoCodec::H264_8Bit;
                let tier_limit = self
                    .decoder
                    .effective_tier_fps(profile.codec, profile.color_space)
                    .min(
                        self.peer_video_capabilities
                            .effective_tier_fps(profile.codec, profile.color_space),
                    )
                    .min(self.negotiated_limit);
                if !self.granted_permissions.contains(PermissionMask::VIEW)
                    || window_epoch == 0
                    || geometry_epoch == 0
                    || profile.max_fps == 0
                    || profile.max_width == 0
                    || profile.max_height == 0
                    || !preferred_ok
                    || !supports(&self.decoder)
                    || (self.verifies_video_profile
                        && (profile.max_fps > tier_limit
                            || !supports(&self.peer_video_capabilities)))
                {
                    return Err(NnError::Protocol("订阅回执超出协商范围".into()));
                }
                let mut profile = profile;
                if !self.verifies_video_profile {
                    profile.max_fps = profile.max_fps.min(60);
                }
                let allowed_codecs = if preferred_codec == Some(VideoCodec::H264_8Bit) {
                    vec![VideoCodec::H264_8Bit]
                } else {
                    [
                        VideoCodec::H264_8Bit,
                        VideoCodec::Hevc8BitMain,
                        VideoCodec::Hevc10BitMain10,
                        VideoCodec::Hevc8Bit444,
                        VideoCodec::Hevc10Bit444,
                    ]
                    .into_iter()
                    .filter(|&c| {
                        self.decoder.supports_codec(c)
                            && (!self.verifies_video_profile
                                || self.peer_video_capabilities.supports_codec(c))
                    })
                    .collect()
                };
                self.subscriptions.bind_with_allowed(
                    window_epoch,
                    geometry_epoch,
                    &profile,
                    allowed_codecs,
                )?;
                Ok((window_epoch, geometry_epoch, profile))
            }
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
        self.subscriptions.unbind(window_epoch);
        write_control_msg(
            &mut self.send,
            &ControlMsg::UnsubscribeTarget { window_epoch },
        )
        .await?;
        match read_control_msg(&mut self.recv).await? {
            ControlMsg::UnsubscribeAck { window_epoch: ack } if ack == window_epoch => Ok(()),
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
        let mut prefs = prefs;
        let fps_cap = host_video::minor_fps_cap(self.peer_minor);
        if self.peer_minor < 2 && (prefs.prefer_444 || prefs.prefer_hdr) {
            // §3.2 旧 Host 偏好回弹保护：拒绝假阳性亮起
            self.last_preference_accepted = Some(false);
            return Err(NnError::LeaseRejected(
                "对端被控端版本不支持 HDR 或 4:4:4 模式".into(),
            ));
        }
        if !self.verifies_video_profile {
            prefs.max_fps = prefs.max_fps.min(60);
            prefs.prefer_444 = false;
            prefs.prefer_hdr = false;
        }
        // 在发送前登记预期手动切换候选集，处理媒体流早于 Ack 到达时的有界暂存
        let mut expected_codecs = vec![VideoCodec::H264_8Bit, VideoCodec::Hevc8BitMain];
        if self.peer_minor >= 2 {
            if prefs.prefer_hdr {
                expected_codecs.push(VideoCodec::Hevc10BitMain10);
                if prefs.prefer_444 {
                    expected_codecs.push(VideoCodec::Hevc10Bit444);
                }
            }
            if prefs.prefer_444 {
                expected_codecs.push(VideoCodec::Hevc8Bit444);
            }
        }
        self.subscriptions.begin_manual_preferences(&expected_codecs);
        self.last_preference_accepted = Some(false);
        write_control_msg(&mut self.send, &ControlMsg::SetStreamPreferences(prefs)).await?;
        match read_control_msg(&mut self.recv).await? {
            ControlMsg::StreamPreferencesAck {
                applied,
                accepted,
                targets,
            } => {
                let requested = if prefs.max_fps == 0 {
                    60
                } else {
                    prefs.max_fps.clamp(15, fps_cap)
                };
                let br_cap = host_video::minor_bitrate_cap_mbps(
                    self.peer_minor,
                    &self.peer_video_capabilities,
                    &self.decoder,
                );
                let high_spec_ok = self.peer_minor < 2
                    || ((!prefs.prefer_444 || applied.prefer_444)
                        && (!prefs.prefer_hdr || applied.prefer_hdr));
                let valid = accepted
                    && high_spec_ok
                    && (!self.verifies_video_profile
                        || (applied.max_fps > 0
                            && applied.max_fps <= self.negotiated_limit.min(requested)
                            && (prefs.max_bitrate_mbps == 0
                                || (applied.max_bitrate_mbps > 0
                                    && applied.max_bitrate_mbps
                                        <= prefs.max_bitrate_mbps.min(br_cap)))
                            && applied.show_remote_cursor == prefs.show_remote_cursor));
                self.last_preference_accepted = Some(valid);
                if !valid {
                    self.subscriptions
                        .finish_manual_preferences(false, false, 0, &[]);
                    return Err(NnError::LeaseRejected("被控端拒绝本次画质设置".into()));
                }
                if self.verifies_video_profile {
                    self.subscriptions.finish_manual_preferences(
                        true,
                        applied.prefer_hdr,
                        applied.max_fps,
                        &targets,
                    );
                } else {
                    self.subscriptions
                        .finish_manual_preferences(true, false, 0, &[]);
                }
                Ok(applied)
            }
            ControlMsg::Error { message } => {
                self.subscriptions
                    .finish_manual_preferences(false, false, 0, &[]);
                Err(NnError::Protocol(message))
            }
            other => {
                self.subscriptions
                    .finish_manual_preferences(false, false, 0, &[]);
                Err(NnError::Protocol(format!(
                    "期望 StreamPreferencesAck，收到 {other:?}"
                )))
            }
        }
    }

    pub async fn request_keyframe(
        &mut self,
        window_epoch: u64,
        due_to_congestion: bool,
    ) -> Result<()> {
        if self.subscriptions.status(window_epoch).is_none() {
            return Err(NnError::Protocol("关键帧请求的订阅已失效".into()));
        }
        write_control_msg(
            &mut self.send,
            &ControlMsg::RequestKeyFrame {
                window_epoch,
                due_to_congestion,
                failed_codec_config_gen: None,
                failed_codec: None,
            },
        )
        .await
    }

    /// RD-056: 同一活跃 window_epoch 与当前代连续 2 个 IDR 异步硬解失败时，经 VIEW 权限上报排除降级。
    pub async fn report_decode_failure(
        &mut self,
        window_epoch: u64,
        failed_codec_config_gen: u32,
        failed_codec: VideoCodec,
    ) -> Result<()> {
        if self.subscriptions.status(window_epoch).is_none() {
            return Err(NnError::Protocol("解码失败上报的订阅已失效".into()));
        }
        let (fg, fc) = if self.peer_minor >= 2 {
            (Some(failed_codec_config_gen), Some(failed_codec))
        } else {
            (None, None)
        };
        write_control_msg(
            &mut self.send,
            &ControlMsg::RequestKeyFrame {
                window_epoch,
                due_to_congestion: false,
                failed_codec_config_gen: fg,
                failed_codec: fc,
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

    /// 应用 Host 经 `StreamKind::Control` 回传的真实发送侧 BBRv3 路径遥测。
    #[allow(clippy::too_many_arguments)]
    pub fn apply_host_path_feedback(
        &self,
        is_relay: bool,
        bbr_bandwidth_bps: Option<u64>,
        tx_bps: u64,
        _abr_target_bps: u32,
        rtt_ms: f32,
        min_rtt_ms: f32,
        loss_pct: f32,
        app_limited: bool,
    ) {
        let mut g = self.host_feedback.lock().unwrap_or_else(|e| e.into_inner());
        *g = HostPathFeedbackState {
            updated_at: Some(Instant::now()),
            is_relay,
            bbr_bandwidth_bps,
            tx_bps,
            rtt_ms: f64::from(rtt_ms),
            min_rtt_ms: f64::from(min_rtt_ms),
            loss_pct,
            app_limited,
        };
    }

    /// 在独立短连探测会话中发起受控下行突发测速（不经过视频接收循环），返回 `(实测带宽 bps, 空载 RTT ms, 满载 RTT ms)`。
    pub async fn run_bandwidth_probe_standalone(
        &mut self,
        target_bytes: u32,
        duration_ms: u16,
        idle_rtt_override_ms: Option<f64>,
    ) -> Result<(u64, f64, f64)> {
        let srtt_ms = {
            let paths = self.conn.paths();
            paths
                .iter()
                .find(|p| p.is_selected())
                .or_else(|| paths.iter().next())
                .map(|p| p.rtt().as_secs_f64() * 1000.0)
                .unwrap_or(0.0)
        };
        let idle_rtt_ms = match idle_rtt_override_ms {
            Some(v) if v > 0.0 => v,
            _ => srtt_ms,
        };

        if self.peer_minor < 3 {
            return Ok((0, idle_rtt_ms, idle_rtt_ms));
        }

        let probe_id: u64 = rand::random();
        write_control_msg(
            &mut self.send,
            &ControlMsg::BandwidthProbeRequest {
                probe_id,
                target_bytes,
                duration_ms,
            },
        )
        .await?;

        match read_control_msg(&mut self.recv).await? {
            ControlMsg::BandwidthProbeAck {
                probe_id: ack_id,
                accepted: true,
                ..
            } if ack_id == probe_id => {}
            ControlMsg::BandwidthProbeAck {
                accepted: false, ..
            } => {
                return Err(NnError::Unauthorized("Host 拒绝了带宽探测请求".into()));
            }
            other => {
                return Err(NnError::Protocol(format!(
                    "期望 BandwidthProbeAck，收到 {other:?}"
                )));
            }
        }

        let accept_timeout = Duration::from_millis(2000);
        let read_window = Duration::from_millis(u64::from(duration_ms.max(400)).saturating_add(450));
        let conn = self.conn.clone();
        let mut uni = tokio::time::timeout(accept_timeout, async {
            loop {
                let mut stream = conn
                    .accept_uni()
                    .await
                    .map_err(|e| NnError::Transport(format!("等待测速流失败: {e}")))?;
                let kind = read_stream_kind(&mut stream).await?;
                if kind != StreamKind::BandwidthProbe {
                    // 跳过可能先到的 HostPathFeedback / Control 推送流，继续等待测速流
                    continue;
                }
                let mut id_buf = [0u8; 8];
                stream
                    .read_exact(&mut id_buf)
                    .await
                    .map_err(|e| NnError::Transport(format!("读取测速流 ID 失败: {e}")))?;
                if u64::from_be_bytes(id_buf) == probe_id {
                    return Ok::<_, NnError>(stream);
                }
            }
        })
        .await
        .map_err(|_| NnError::Transport("等待测速流建连超时".into()))??;

        let mut buf = [0u8; 32 * 1024];
        let mut samples: Vec<(Instant, u64)> = Vec::with_capacity(256);
        let mut total_bytes: u64 = 0;
        let mut peak_loaded_rtt = idle_rtt_ms;
        let mut chunks = 0u32;
        let read_deadline = tokio::time::Instant::now() + read_window;

        loop {
            match tokio::time::timeout_at(read_deadline, uni.read(&mut buf)).await {
                Ok(Ok(Some(n))) if n > 0 => {
                    let now = Instant::now();
                    total_bytes += n as u64;
                    samples.push((now, total_bytes));
                    chunks = chunks.wrapping_add(1);
                    // 仅在跳过前段 SRTT 收敛（>= 512 KiB 且 >= 16 块）后采集满载 RTT，
                    // 避免 QUIC initial_rtt=15ms 尚未衰减完毕被误判为缓冲膨胀。
                    if total_bytes >= 512 * 1024 && chunks >= 16 && chunks.is_multiple_of(8) {
                        if let Some(cur_rtt) = conn
                            .paths()
                            .iter()
                            .find(|p| p.is_selected())
                            .map(|p| p.rtt().as_secs_f64() * 1000.0)
                        {
                            if cur_rtt > peak_loaded_rtt {
                                peak_loaded_rtt = cur_rtt;
                            }
                        }
                    }
                }
                Ok(Ok(_)) => break, // 正常 FIN（高速链路提前传完计划字节）
                Err(_) => {
                    // 采样时间窗届满（中低速或窄带链路）：主动发送 STOP_SENDING 止损并按已交付字节计算真实稳态带宽
                    let _ = uni.stop(0u32.into());
                    break;
                }
                Ok(Err(e)) => {
                    if total_bytes >= 64 * 1024 {
                        break;
                    }
                    return Err(NnError::Transport(format!("读取测速流中断: {e}")));
                }
            }
        }

        if let Some(cur_rtt) = conn
            .paths()
            .iter()
            .find(|p| p.is_selected())
            .map(|p| p.rtt().as_secs_f64() * 1000.0)
        {
            if cur_rtt > peak_loaded_rtt {
                peak_loaded_rtt = cur_rtt;
            }
        }

        // 剔除前 35% BBR 慢启动爬坡区间，取后 65% 稳态传输窗计算真实可持续吞吐
        let bps = if samples.len() >= 2 && total_bytes >= 64 * 1024 {
            let (t_first, b_first) = samples[0];
            let (t_last, b_last) = *samples.last().unwrap();
            let full_dt = t_last.saturating_duration_since(t_first).as_secs_f64();
            let warmup_cutoff = t_first + Duration::from_secs_f64((full_dt * 0.35).max(0.0));
            let (t0, b0) = samples
                .iter()
                .copied()
                .find(|(ts, _)| *ts >= warmup_cutoff)
                .filter(|(ts, b)| {
                    t_last.saturating_duration_since(*ts).as_secs_f64() >= 0.005
                        && b_last.saturating_sub(*b) >= 32 * 1024
                })
                .unwrap_or((t_first, b_first));
            let dt = t_last.saturating_duration_since(t0).as_secs_f64();
            let bytes = b_last.saturating_sub(b0);
            if dt >= 0.002 && bytes >= 32 * 1024 {
                ((bytes as f64) * 8.0 / dt) as u64
            } else {
                0
            }
        } else {
            0
        };

        Ok((bps, idle_rtt_ms, peak_loaded_rtt))
    }

    pub fn paths(&self) -> Vec<PathSnapshot> {
        let now = Instant::now();
        let direct_cap_bps = u64::from(host_video::minor_bitrate_cap_mbps(
            self.peer_minor,
            &self.peer_video_capabilities,
            &self.decoder,
        ))
        .saturating_mul(1_000_000);
        let relay_cap_bps = u64::from(host_video::RELAY_HARD_CAP_BPS);
        let host_fb = self
            .host_feedback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let host_fb_fresh = host_fb
            .updated_at
            .is_some_and(|ts| now.saturating_duration_since(ts) <= Duration::from_secs(6));

        let mut samples = self.path_samples.lock().unwrap_or_else(|e| e.into_inner());
        let mut live_ips: Vec<std::net::IpAddr> = Vec::new();
        let mut out = Vec::new();

        for p in self.conn.paths().iter() {
            let remote_addr = match p.remote_addr() {
                TransportAddr::Ip(sock) => {
                    live_ips.push(sock.ip());
                    format!("ip:{sock}")
                }
                TransportAddr::Relay(url) => format!("relay:{url}"),
                other => format!("{other:?}"),
            };
            let ps = p.stats();
            let rtt_ms = ps.rtt.as_secs_f64() * 1000.0;
            let rx_bytes = ps.udp_rx.bytes;
            let tx_bytes = ps.udp_tx.bytes;
            let sent_pkts = ps.sent_packets;
            let lost_pkts = ps.lost_packets;

            let (rx_bps, tx_bps, peak_bps, loss_pct) = match samples.get_mut(&remote_addr) {
                Some(prev) => {
                    let dt = now.saturating_duration_since(prev.ts).as_secs_f64();
                    if dt >= 0.25 {
                        let d_rx = rx_bytes.saturating_sub(prev.rx_bytes);
                        let d_tx = tx_bytes.saturating_sub(prev.tx_bytes);
                        let d_sent = sent_pkts.saturating_sub(prev.sent_pkts);
                        let d_lost = lost_pkts.saturating_sub(prev.lost_pkts);
                        let r_bps = ((d_rx as f64) * 8.0 / dt) as u64;
                        let t_bps = ((d_tx as f64) * 8.0 / dt) as u64;
                        let l_pct = if d_sent >= 5 {
                            ((d_lost as f32) * 100.0 / (d_sent as f32)).clamp(0.0, 100.0)
                        } else {
                            0.0
                        };
                        prev.ts = now;
                        prev.rx_bytes = rx_bytes;
                        prev.tx_bytes = tx_bytes;
                        prev.sent_pkts = sent_pkts;
                        prev.lost_pkts = lost_pkts;
                        prev.last_rx_bps = r_bps;
                        prev.last_tx_bps = t_bps;
                        prev.peak_bps = prev.peak_bps.max(r_bps).max(t_bps);
                        prev.last_loss_pct = l_pct;
                        (r_bps, t_bps, prev.peak_bps, l_pct)
                    } else {
                        (
                            prev.last_rx_bps,
                            prev.last_tx_bps,
                            prev.peak_bps,
                            prev.last_loss_pct,
                        )
                    }
                }
                None => {
                    samples.insert(
                        remote_addr.clone(),
                        PathSampleWindow {
                            ts: now,
                            rx_bytes,
                            tx_bytes,
                            sent_pkts,
                            lost_pkts,
                            last_rx_bps: 0,
                            last_tx_bps: 0,
                            peak_bps: 0,
                            last_loss_pct: 0.0,
                        },
                    );
                    (0, 0, 0, 0.0)
                }
            };

            let protocol_cap_bps = if p.is_relay() {
                relay_cap_bps
            } else {
                direct_cap_bps
            };

            // 选中路径优先采纳 Host 发送侧真实 BBRv3 瓶颈带宽（仅非空闲受限时视为实测值，杜绝静止桌面误报）
            let (host_bbr_bps, queue_delay_ms, bandwidth_measured, max_bandwidth_bps) =
                if p.is_selected() && host_fb_fresh && host_fb.is_relay == p.is_relay() {
                    let q_delay = (host_fb.rtt_ms - host_fb.min_rtt_ms).max(0.0);
                    let valid_host_bbr = host_fb
                        .bbr_bandwidth_bps
                        .filter(|&b| b > 0 && !host_fb.app_limited && host_fb.tx_bps >= 2_500_000);
                    if let Some(hb) = valid_host_bbr {
                        // 使用当前 Host BBR 实测带宽与当前实时收发吞吐（不混入历史峰值 peak_bps，
                        // 避免链路中途降速/限速后被历史高点掩盖低带宽瓶颈）。
                        let real_max = hb
                            .max(host_fb.tx_bps)
                            .max(rx_bps)
                            .min(protocol_cap_bps);
                        (hb, q_delay, true, real_max)
                    } else {
                        let est = estimate_path_max_bandwidth_bps(
                            ps.bandwidth_estimate,
                            ps.cwnd,
                            rtt_ms,
                            peak_bps,
                            protocol_cap_bps,
                        );
                        (0, q_delay, false, est)
                    }
                } else {
                    let est = estimate_path_max_bandwidth_bps(
                        ps.bandwidth_estimate,
                        ps.cwnd,
                        rtt_ms,
                        peak_bps,
                        protocol_cap_bps,
                    );
                    (0, 0.0, false, est)
                };

            let is_low_bandwidth_trap = !p.is_relay()
                && bandwidth_measured
                && max_bandwidth_bps > 0
                && max_bandwidth_bps < 35_000_000
                && rtt_ms < 25.0;

            out.push(PathSnapshot {
                remote_addr,
                is_selected: p.is_selected(),
                is_direct_ip: p.is_ip(),
                is_relay: p.is_relay(),
                rtt_ms,
                rx_bps,
                tx_bps,
                peak_bps,
                max_bandwidth_bps,
                protocol_cap_bps,
                cwnd_bytes: ps.cwnd,
                loss_pct: if p.is_selected() && host_fb_fresh {
                    loss_pct.max(host_fb.loss_pct)
                } else {
                    loss_pct
                },
                is_probed_candidate: false,
                host_bbr_bandwidth_bps: host_bbr_bps,
                queue_delay_ms,
                bandwidth_measured,
                is_low_bandwidth_trap,
            });
        }
        drop(samples);

        const PROBE_BASELINE_CWND: u64 = 512 * 1024;
        for &(sock, rtt_ms) in &self.local_probe_rtts {
            if live_ips.contains(&sock.ip()) {
                continue;
            }
            let max_bandwidth_bps = estimate_path_max_bandwidth_bps(
                None,
                PROBE_BASELINE_CWND,
                rtt_ms,
                0,
                direct_cap_bps,
            );
            out.push(PathSnapshot {
                remote_addr: format!("ip:{sock}"),
                is_selected: false,
                is_direct_ip: true,
                is_relay: false,
                rtt_ms,
                rx_bps: 0,
                tx_bps: 0,
                peak_bps: 0,
                max_bandwidth_bps,
                protocol_cap_bps: direct_cap_bps,
                cwnd_bytes: 0,
                loss_pct: 0.0,
                is_probed_candidate: true,
                host_bbr_bandwidth_bps: 0,
                queue_delay_ms: 0.0,
                bandwidth_measured: false,
                is_low_bandwidth_trap: false,
            });
        }

        out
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
        let sel = paths
            .iter()
            .find(|p| p.is_selected())
            .or_else(|| paths.iter().next());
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
                        if let Ok(mut fresh) = conn_writer.open_uni().await {
                            let _ = fresh.set_priority(STREAM_PRIORITY_INPUT);
                            if write_stream_kind(&mut fresh, StreamKind::Input)
                                .await
                                .is_ok()
                                && write_fast_input(&mut fresh, &pkt).await.is_ok()
                            {
                                stream = Some(fresh);
                            }
                        }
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
                if self
                    .conn
                    .send_datagram(Bytes::copy_from_slice(&hdr))
                    .is_ok()
                {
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
    receive_video_segment_body(recv, hub).await
}

/// 在已读取 `StreamKind::VideoSegment` 首字节后接收整条闭环 GOP 视频分段。
pub async fn receive_video_segment_body(
    mut recv: RecvStream,
    hub: Arc<Mutex<VideoReceiverHub>>,
) -> Result<SegmentRxSummary> {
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

    pub(super) async fn spawn_host(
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
        let ro_ticket = host_ep.issue_ticket(60, PermissionMask::READ_ONLY).unwrap();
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
        assert!(session
            .send_input(
                session.session_epoch,
                1,
                1,
                1,
                InputAction::KeyDown { scancode: 0x04 }
            )
            .await
            .is_err());
        let (wire, geometry, _) = session
            .subscribe_target(ShareScope::Display { display_id: 0 }, None)
            .await
            .unwrap();
        // 合法输入通过
        session
            .send_input(
                session.session_epoch,
                wire,
                geometry,
                1,
                InputAction::KeyDown { scancode: 0x04 },
            )
            .await
            .unwrap();
        // 旧代输入拒绝
        assert!(session
            .send_input(
                session.session_epoch - 1,
                wire,
                geometry,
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
        let (ctrl_as_host_ep, _ctrl_state, ctrl_host_task) = spawn_host(&ctrl_id, ctrl_trust).await;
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

        let host_state = Arc::new(Mutex::new(HostState::new(
            host_ep.id(),
            TrustStore::default(),
        )));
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
        let planned = sess
            .start_video_bench(2, 3, 6, 16 * 1024, true)
            .await
            .unwrap();
        assert_eq!(planned, 6);

        let hub = Arc::new(Mutex::new(VideoReceiverHub::default()));
        let conn_rx = sess.conn.clone();
        let hub_rx = Arc::clone(&hub);
        let rx_task = tokio::spawn(async move {
            let mut summaries = Vec::new();
            while summaries.len() < planned as usize {
                let mut stream = conn_rx.accept_uni().await.unwrap();
                match read_stream_kind(&mut stream).await {
                    Ok(StreamKind::VideoSegment) => {
                        let h = Arc::clone(&hub_rx);
                        summaries.push(tokio::spawn(async move {
                            receive_video_segment_body(stream, h).await.unwrap()
                        }));
                    }
                    Err(NnError::Io(_)) => {
                        summaries.push(tokio::spawn(async move {
                            SegmentRxSummary {
                                window_epoch: 0,
                                segment_id: 0,
                                frames_delivered: 0,
                                ended_by_reset: true,
                            }
                        }));
                    }
                    Ok(_) => continue,
                    Err(e) => panic!("unexpected stream kind error: {e:?}"),
                }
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
            buttons: AtomicU64,
            keys: AtomicU64,
            imes: AtomicU64,
        }
        impl HostHooks for CountingHooks {
            fn on_input(&self, _w: u64, _g: u64, action: &InputAction) {
                match action {
                    InputAction::MouseMove { .. } => {
                        self.moves.fetch_add(1, Ordering::Relaxed);
                    }
                    InputAction::MouseDown { .. } | InputAction::MouseUp { .. } => {
                        self.buttons.fetch_add(1, Ordering::Relaxed);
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
            buttons: AtomicU64::new(0),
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
        let (wire, geometry, _) = sess
            .subscribe_target(ShareScope::Display { display_id: 0 }, None)
            .await
            .unwrap();

        let fast = sess.create_fast_input_sender();
        // 连续高频无阻塞发送 100 次 Datagram 鼠标移动 + 2 次鼠标点击 + 20 次二进制键盘 + 1 次 IME
        for seq in 1..=100u64 {
            assert!(fast.send_fast(
                wire,
                geometry,
                seq,
                InputAction::MouseMove {
                    norm_x: (seq as f32) / 100.0,
                    norm_y: 0.5,
                },
            ));
        }
        assert!(fast.send_fast(
            wire,
            geometry,
            101,
            InputAction::MouseDown {
                button: 1,
                norm_x: 0.5,
                norm_y: 0.5,
            },
        ));
        assert!(fast.send_fast(
            wire,
            geometry,
            102,
            InputAction::MouseUp {
                button: 1,
                norm_x: 0.5,
                norm_y: 0.5,
            },
        ));
        for seq in 103..=122u64 {
            assert!(fast.send_fast(wire, geometry, seq, InputAction::KeyDown { scancode: 0x04 }));
        }
        assert!(fast.send_fast(
            wire,
            geometry,
            123,
            InputAction::ImeCommit {
                utf8: "极速中文".into(),
            }
        ));

        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(hooks.moves.load(Ordering::Relaxed) >= 50);
        assert_eq!(hooks.buttons.load(Ordering::Relaxed), 2);
        assert_eq!(hooks.keys.load(Ordering::Relaxed), 20);
        assert_eq!(hooks.imes.load(Ordering::Relaxed), 1);

        drop(fast);
        drop(sess);
        host_task.abort();
        ctrl_ep.close().await;
        host_ep.close().await;
    }

    #[tokio::test]
    async fn reconnect_after_closed_session_immediately_reclaims_input_lease() {
        let host_id = DeviceIdentity::generate();
        let ctrl_id = DeviceIdentity::generate();
        let (host_ep, host_state, host_task) = spawn_host(&host_id, TrustStore::default()).await;

        let ticket = host_ep
            .issue_ticket(60, PermissionMask::FULL_CONTROL)
            .unwrap();
        host_state.lock().await.tickets.register(ticket.clone());

        let ctrl_ep1 = NnEndpoint::bind(&ctrl_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();
        let mut sess1 = ControllerSession::connect_with_ticket(
            &ctrl_ep1,
            &ticket,
            "ctrl-first",
            PermissionMask::FULL_CONTROL,
        )
        .await
        .unwrap();
        sess1.acquire_input_lease(30_000).await.unwrap();
        // 模拟网络突断：主动关闭旧连接，不等待 30s 租期自然过期
        sess1.conn.close(0u32.into(), b"abrupt_drop");
        tokio::time::sleep(Duration::from_millis(30)).await;

        let ctrl_ep2 = NnEndpoint::bind(&ctrl_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();
        let mut host_addr = EndpointAddr::new(host_ep.id());
        for a in host_ep.allowed_direct_addrs() {
            host_addr = host_addr.with_ip_addr(*a);
        }
        let mut sess2 = ControllerSession::connect_persisted(
            &ctrl_ep2,
            &host_addr,
            "ctrl-reconnect",
            PermissionMask::FULL_CONTROL,
        )
        .await
        .unwrap();
        sess2
            .acquire_input_lease(30_000)
            .await
            .expect("断连后重连应能立即回收旧会话租约");

        drop(sess2);
        drop(sess1);
        host_task.abort();
        ctrl_ep2.close().await;
        ctrl_ep1.close().await;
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
        let ticket = host_ep
            .issue_ticket(60, PermissionMask::FULL_CONTROL)
            .unwrap();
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
            classify_nat_diag_code(
                false,
                "standby",
                true,
                true,
                false,
                Some(false),
                Some(false)
            ),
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
        let ro_ticket = host_ep
            .issue_ticket(300, PermissionMask::READ_ONLY)
            .unwrap();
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
                        DisplayMode {
                            width: 3840,
                            height: 2160,
                            refresh_hz: 60,
                        },
                        DisplayMode {
                            width: 2560,
                            height: 1440,
                            refresh_hz: 120,
                        },
                        DisplayMode {
                            width: 1920,
                            height: 1200,
                            refresh_hz: 60,
                        },
                        DisplayMode {
                            width: 1920,
                            height: 1080,
                            refresh_hz: 120,
                        },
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
        let switched = sess
            .set_display_mode(0, 1728, 1117, 60, true)
            .await
            .unwrap();
        assert_eq!(
            (switched.current_width, switched.current_height),
            (1920, 1200)
        );

        assert!(sess
            .set_stream_preferences(StreamPreferences::default())
            .await
            .is_err());
        assert!(hooks.last_prefs.lock().unwrap().is_none());
        sess.acquire_input_lease(5000).await.unwrap();
        let applied = sess
            .set_stream_preferences(StreamPreferences {
                max_fps: 120,
                max_bitrate_mbps: 35,
                show_remote_cursor: true,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(applied.max_fps, 60);
        assert_eq!(applied.max_bitrate_mbps, 35);
        assert!(applied.show_remote_cursor);
        assert!(hooks.last_prefs.lock().unwrap().is_none());
        sess.subscribe_target(ShareScope::Display { display_id: 0 }, None)
            .await
            .unwrap();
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
