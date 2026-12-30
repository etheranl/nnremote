//! 多通道主动短测速与「带宽优先 · 避开低延迟低带宽陷阱」综合选路引擎。
//!
//! 设计原则：
//! 1. **顺序隔离测速（绝不并发争抢同一物理网卡）**：依次对 `LanOnly`、`TailnetOnly`、`PublicP2P`
//!    （及可选自建中继 `AllowSelfHostedWan`）建立短时只读探测会话，向 Host 请求 350ms / 6 MiB 受控
//!    不可压缩突发包列，测出每条通道真实的空载延迟、满载延迟膨胀（ΔRTT）与可持续交付带宽（bps）；
//! 2. **绝不干扰活跃会话**：仅请求 `PermissionMask::VIEW`，不申请 `InputLease`，不订阅视频流，
//!    数据走低优先级 `StreamKind::BandwidthProbe` 单向流；
//! 3. **客观区分「低延迟但低带宽」陷阱**：如某直连通道延迟 < 25ms 但实测带宽 < 35 Mbps，
//!    标记 `is_low_bandwidth_trap = true`，在综合评分中让位于带宽充裕（即使延迟略高几毫秒）的通道。

use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use iroh::EndpointId;
use serde::{Deserialize, Serialize};

use crate::ffi::{
    NN_POLICY_ALLOW_SELF_HOSTED_WAN, NN_POLICY_LAN_ONLY, NN_POLICY_PUBLIC_P2P,
    NN_POLICY_TAILNET_ONLY,
};
use crate::identity::{DeviceIdentity, PermissionMask, TrustStore};
use crate::policy::{is_lan_private_ip, is_tailscale_ip, NetworkPolicy};
use crate::proto::CodecCapabilities;
use crate::transport::{CongestionMode, ControllerSession, EndpointBindOptions, NnEndpoint};

/// 「低延迟但低带宽」受限直连判定阈值（35 Mbps + 空载延迟 < 25 ms）。
pub const LOW_BW_TRAP_THRESHOLD_BPS: u64 = 35_000_000;
pub const LOW_LATENCY_THRESHOLD_MS: f64 = 25.0;

const DIRECT_PROTOCOL_CAP_BPS: u64 = 500_000_000;
const RELAY_PROTOCOL_CAP_BPS: u64 = 12_000_000;
const PROBE_TARGET_BYTES: u32 = 12 * 1024 * 1024;
const PROBE_DURATION_MS: u16 = 500;

/// 单条候选通道的主动测速结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChannelProbeResult {
    /// 对应 FFI 策略枚举值（`NN_POLICY_LAN_ONLY=7`、`NN_POLICY_TAILNET_ONLY=1`、`NN_POLICY_PUBLIC_P2P=5` 等）。
    pub policy_id: u8,
    /// 实际命中的传输通道分类：`"lan" | "tailscale" | "ipv6" | "p2p" | "relay"`。
    pub channel_kind: String,
    pub reachable: bool,
    pub is_relay: bool,
    pub remote_addr: String,
    /// 空载 RTT（ms）。
    pub idle_rtt_ms: f64,
    /// 满载突发测速期间峰值 RTT（ms）；`loaded_rtt_ms - idle_rtt_ms` 反映缓冲膨胀（Bufferbloat）。
    pub loaded_rtt_ms: f64,
    /// 实测可持续下行交付带宽（bps）；`0` 表示对端版本暂不支持主动测速或通道不可达。
    pub measured_bandwidth_bps: u64,
    /// 通道协议硬顶（bps：直连 500 Mbps，中继 12 Mbps）。
    pub protocol_cap_bps: u64,
    /// 综合远程桌面选路得分（越高越优）。
    pub score: f64,
    /// `true` 表示低延迟但低带宽的窄管子（空载延迟 < 25ms 且实测带宽 < 35 Mbps）。
    pub is_low_bandwidth_trap: bool,
    /// 简明诊断说明（如不可达原因或旧端提示）。
    pub note: String,
}

/// 一次全通道顺序测速的汇总报告。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChannelProbeReport {
    pub host_id: String,
    pub high_spec_target: bool,
    pub measured_at_unix_s: u64,
    pub channels: Vec<ChannelProbeResult>,
    /// 综合带宽与延迟后推荐切入的策略 ID（供「自动」模式自动优选避开窄带宽陷阱）。
    pub recommended_policy_id: Option<u8>,
    pub recommended_channel_kind: Option<String>,
    pub recommendation_reason: String,
}

/// 按远程桌面画质需求对单通道打分，明确区分「低延迟低带宽」与「高带宽低延迟」。
///
/// 返回 `(综合得分, 是否属于低延迟低带宽陷阱)`：
/// - Tier 3（带宽满足远程桌面目标门槛 `>= 50 Mbps` / 高规格 `>= 120 Mbps` 的直连）：1000 分起步，带宽充足后优先低延迟与低缓冲膨胀；
/// - Tier 2（中等可用直连 `25..target Mbps`）：500 分起步；
/// - Tier 1（低带宽直连 `< 25 Mbps`）：200 分起步（延迟 < 25ms 时标记 `is_low_bandwidth_trap = true`）；
/// - Tier 0（中继路径）：50 分起步，仅作兜底。
pub fn score_channel_for_remote_desktop(
    idle_rtt_ms: f64,
    loaded_rtt_ms: f64,
    measured_bps: u64,
    protocol_cap_bps: u64,
    is_relay: bool,
    high_spec_target: bool,
) -> (f64, bool) {
    let is_low_bandwidth_trap = !is_relay
        && measured_bps > 0
        && measured_bps < LOW_BW_TRAP_THRESHOLD_BPS
        && idle_rtt_ms < LOW_LATENCY_THRESHOLD_MS;

    let effective_bps = if measured_bps > 0 {
        measured_bps.min(protocol_cap_bps.max(1))
    } else {
        0
    };
    let effective_mbps = (effective_bps as f64) / 1_000_000.0;
    let queue_bloat_ms = (loaded_rtt_ms - idle_rtt_ms).max(0.0);
    let target_mbps = if high_spec_target { 120.0 } else { 50.0 };

    let score = if is_relay {
        50.0 + effective_mbps * 2.0 - idle_rtt_ms * 0.5 - queue_bloat_ms * 0.25
    } else if measured_bps == 0 {
        // 对端旧版本未支持主动测速时，按保守中等分 + RTT 排序
        450.0 - idle_rtt_ms * 3.0
    } else if effective_mbps >= target_mbps {
        1000.0 + effective_mbps.min(500.0) * 0.25 - idle_rtt_ms * 4.0 - queue_bloat_ms * 2.0
    } else if effective_mbps >= 25.0 {
        500.0 + effective_mbps * 3.0 - idle_rtt_ms * 2.5 - queue_bloat_ms * 1.5
    } else {
        200.0 + effective_mbps * 4.0 - idle_rtt_ms * 1.5 - queue_bloat_ms
    };

    (score, is_low_bandwidth_trap)
}

fn classify_channel_kind(is_relay: bool, remote_addr: &str, fallback_policy_id: u8) -> String {
    if is_relay {
        return "relay".into();
    }
    let cleaned = remote_addr
        .strip_prefix("ip:")
        .or_else(|| remote_addr.strip_prefix("relay:"))
        .unwrap_or(remote_addr);
    if let Ok(sock) = cleaned.parse::<SocketAddr>() {
        if is_tailscale_ip(sock.ip()) {
            return "tailscale".into();
        }
        if is_lan_private_ip(sock.ip()) {
            return "lan".into();
        }
        if sock.is_ipv6() {
            return "ipv6".into();
        }
        return "p2p".into();
    }
    match fallback_policy_id {
        NN_POLICY_LAN_ONLY => "lan".into(),
        NN_POLICY_TAILNET_ONLY => "tailscale".into(),
        _ => "p2p".into(),
    }
}

fn channel_label_zh(kind: &str) -> &'static str {
    match kind {
        "lan" => "局域网直连",
        "tailscale" => "Tailscale 直连",
        "ipv6" => "IPv6 公网直连",
        "p2p" => "公网 P2P 打洞",
        "relay" => "加密中继",
        _ => "直连通道",
    }
}

#[allow(clippy::too_many_arguments)]
async fn probe_single_policy(
    identity: &DeviceIdentity,
    target: &iroh::EndpointAddr,
    policy: NetworkPolicy,
    policy_id: u8,
    connect_timeout: Duration,
    wait_punch_upgrade: bool,
    client_label: &str,
    capabilities: &CodecCapabilities,
    high_spec_target: bool,
) -> ChannelProbeResult {
    let default_kind = match policy_id {
        NN_POLICY_LAN_ONLY => "lan",
        NN_POLICY_TAILNET_ONLY => "tailscale",
        NN_POLICY_PUBLIC_P2P => "p2p",
        _ => "p2p",
    }
    .to_string();

    let bind_opts = EndpointBindOptions {
        udp_port: 0,
        congestion: CongestionMode::Bbr3,
        prefer_stable_port: false,
        enable_local_discovery: false,
        wait_for_relay_online: false,
    };

    let endpoint = match NnEndpoint::bind_with_options(identity, policy.clone(), bind_opts).await {
        Ok(ep) => ep.with_decoder(capabilities.clone()),
        Err(e) => {
            return ChannelProbeResult {
                policy_id,
                channel_kind: default_kind,
                reachable: false,
                is_relay: false,
                remote_addr: String::new(),
                idle_rtt_ms: 0.0,
                loaded_rtt_ms: 0.0,
                measured_bandwidth_bps: 0,
                protocol_cap_bps: DIRECT_PROTOCOL_CAP_BPS,
                score: -1.0,
                is_low_bandwidth_trap: false,
                note: format!("本地不可用: {e}"),
            };
        }
    };

    let mut session = match tokio::time::timeout(
        connect_timeout,
        ControllerSession::connect_persisted(&endpoint, target, client_label, PermissionMask::VIEW),
    )
    .await
    {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            endpoint.close().await;
            return ChannelProbeResult {
                policy_id,
                channel_kind: default_kind,
                reachable: false,
                is_relay: false,
                remote_addr: String::new(),
                idle_rtt_ms: 0.0,
                loaded_rtt_ms: 0.0,
                measured_bandwidth_bps: 0,
                protocol_cap_bps: DIRECT_PROTOCOL_CAP_BPS,
                score: -1.0,
                is_low_bandwidth_trap: false,
                note: format!("连接失败: {e}"),
            };
        }
        Err(_) => {
            endpoint.close().await;
            return ChannelProbeResult {
                policy_id,
                channel_kind: default_kind,
                reachable: false,
                is_relay: false,
                remote_addr: String::new(),
                idle_rtt_ms: 0.0,
                loaded_rtt_ms: 0.0,
                measured_bandwidth_bps: 0,
                protocol_cap_bps: DIRECT_PROTOCOL_CAP_BPS,
                score: -1.0,
                is_low_bandwidth_trap: false,
                note: "探测超时".into(),
            };
        }
    };

    // 公网 P2P 模式若初始经 Relay 握手，给最多 1200ms 等待 NAT 打洞升级到“策略允许的公网直连”再测真实直连带宽
    if wait_punch_upgrade {
        let upgrade_deadline = tokio::time::Instant::now() + Duration::from_millis(1200);
        loop {
            let paths = session.paths();
            let on_allowed_direct = paths.iter().any(|p| {
                p.is_selected
                    && !p.is_relay
                    && p.remote_addr
                        .strip_prefix("ip:")
                        .and_then(|s| s.parse::<SocketAddr>().ok())
                        .is_some_and(|sock| policy.is_ip_allowed(sock.ip()))
            });
            if on_allowed_direct || tokio::time::Instant::now() >= upgrade_deadline {
                break;
            }
            let _ = session.ping(1).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    // 测速前执行 8 次快速 Ping 预热（总预算 <= 300ms）：
    // 1) 让 QUIC SRTT 迅速从 initial_rtt=15ms 收敛到真实链路 RTT（如千兆有线 ~1.2ms），避免拖慢短窗 BBR 步调；
    // 2) 直接取后段中位数作为精确空载 RTT，不再受 7/8 EWMA 初始残留值污染。
    let mut ping_rtts_ms: Vec<f64> = Vec::with_capacity(8);
    let warmup_deadline = tokio::time::Instant::now() + Duration::from_millis(300);
    for seq in 10u64..18 {
        if seq >= 12 && tokio::time::Instant::now() >= warmup_deadline {
            break;
        }
        if let Ok(dur) = session.ping(seq).await {
            let ms = dur.as_secs_f64() * 1000.0;
            if ms > 0.0 {
                ping_rtts_ms.push(ms);
            }
        }
    }
    let ping_idle_rtt_ms = if ping_rtts_ms.len() >= 3 {
        let mut tail = ping_rtts_ms[1..].to_vec();
        tail.sort_by(|a, b| a.total_cmp(b));
        Some(tail[tail.len() / 2])
    } else if !ping_rtts_ms.is_empty() {
        ping_rtts_ms.sort_by(|a, b| a.total_cmp(b));
        Some(ping_rtts_ms[ping_rtts_ms.len() / 2])
    } else {
        None
    };

    let (measured_bps, idle_rtt_ms, loaded_rtt_ms, note) = match session
        .run_bandwidth_probe_standalone(PROBE_TARGET_BYTES, PROBE_DURATION_MS, ping_idle_rtt_ms)
        .await
    {
        Ok((bps, idle, loaded)) => {
            let note = if bps == 0 && session.peer_minor < 3 {
                "对端版本暂不支持主动测速".to_string()
            } else {
                String::new()
            };
            (bps, idle, loaded, note)
        }
        Err(e) => {
            let paths = session.paths();
            let rtt = paths
                .iter()
                .find(|p| p.is_selected)
                .or_else(|| paths.first())
                .map_or(0.0, |p| p.rtt_ms);
            (0, rtt, rtt, format!("测速受限: {e}"))
        }
    };

    let paths = session.paths();
    let sel = paths
        .iter()
        .find(|p| p.is_selected)
        .or_else(|| paths.first());
    let (is_relay, remote_addr, final_rtt) = sel
        .map(|p| (p.is_relay, p.remote_addr.clone(), p.rtt_ms))
        .unwrap_or_else(|| (false, String::new(), idle_rtt_ms));
    let idle_rtt = if idle_rtt_ms > 0.0 {
        idle_rtt_ms
    } else {
        final_rtt
    };
    let loaded_rtt = loaded_rtt_ms.max(idle_rtt);
    let protocol_cap_bps = if is_relay {
        RELAY_PROTOCOL_CAP_BPS
    } else {
        DIRECT_PROTOCOL_CAP_BPS
    };
    let channel_kind = classify_channel_kind(is_relay, &remote_addr, policy_id);
    let (score, is_low_bandwidth_trap) = score_channel_for_remote_desktop(
        idle_rtt,
        loaded_rtt,
        measured_bps,
        protocol_cap_bps,
        is_relay,
        high_spec_target,
    );

    session.conn.close(0u32.into(), b"channel_probe_done");
    endpoint.close().await;

    ChannelProbeResult {
        policy_id,
        channel_kind,
        reachable: true,
        is_relay,
        remote_addr,
        idle_rtt_ms: idle_rtt,
        loaded_rtt_ms: loaded_rtt,
        measured_bandwidth_bps: measured_bps,
        protocol_cap_bps,
        score,
        is_low_bandwidth_trap,
        note,
    }
}

/// 对已配对 Host 依次执行多通道真实带宽与延迟探测，并给出带宽优先的推荐策略。
pub async fn probe_channels_for_host(
    identity: &DeviceIdentity,
    trust: &TrustStore,
    host_id: EndpointId,
    custom_relay_url: Option<&str>,
    client_label: &str,
    capabilities: &CodecCapabilities,
    high_spec_target: bool,
) -> ChannelProbeReport {
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let Some(record) = trust.get_known_host(&host_id) else {
        return ChannelProbeReport {
            host_id: host_id.to_string(),
            high_spec_target,
            measured_at_unix_s: now_s,
            channels: Vec::new(),
            recommended_policy_id: None,
            recommended_channel_kind: None,
            recommendation_reason: "未在信任列表中找到该主机，请先完成配对。".into(),
        };
    };
    let mut target = iroh::EndpointAddr::new(host_id);
    for addr in &record.direct_addrs {
        target = target.with_ip_addr(*addr);
    }
    for url in &record.relay_urls {
        if let Ok(parsed) = url.parse() {
            target = target.with_relay_url(parsed);
        }
    }

    let mut plan: Vec<(NetworkPolicy, u8, Duration, bool)> = vec![
        (
            NetworkPolicy::LanOnly,
            NN_POLICY_LAN_ONLY,
            Duration::from_millis(1500),
            false,
        ),
        (
            NetworkPolicy::TailnetOnly,
            NN_POLICY_TAILNET_ONLY,
            Duration::from_millis(1500),
            false,
        ),
        (
            NetworkPolicy::PublicP2P,
            NN_POLICY_PUBLIC_P2P,
            Duration::from_millis(3200),
            true,
        ),
    ];

    if let Some(url) = custom_relay_url.map(str::trim).filter(|s| !s.is_empty()) {
        plan.push((
            NetworkPolicy::AllowSelfHostedWan {
                relay_urls: vec![url.to_string()],
            },
            NN_POLICY_ALLOW_SELF_HOSTED_WAN,
            Duration::from_millis(2500),
            false,
        ));
    }

    let mut channels = Vec::with_capacity(plan.len());
    for (policy, pid, timeout, wait_punch) in plan {
        let res = probe_single_policy(
            identity,
            &target,
            policy,
            pid,
            timeout,
            wait_punch,
            client_label,
            capabilities,
            high_spec_target,
        )
        .await;
        channels.push(res);
    }

    let best = channels
        .iter()
        .filter(|c| c.reachable)
        .max_by(|a, b| a.score.total_cmp(&b.score));

    let has_trap = channels.iter().any(|c| c.reachable && c.is_low_bandwidth_trap);

    let (recommended_policy_id, recommended_channel_kind, recommendation_reason) = match best {
        Some(winner) => {
            let label = channel_label_zh(&winner.channel_kind);
            let bw_mbps = (winner.measured_bandwidth_bps as f64) / 1_000_000.0;
            let reason = if winner.measured_bandwidth_bps > 0 {
                if has_trap && !winner.is_low_bandwidth_trap {
                    format!(
                        "推荐 {label}（实测 {:.0} Mbps · {:.1} ms），已避开低延迟窄带宽通道",
                        bw_mbps, winner.idle_rtt_ms
                    )
                } else {
                    format!(
                        "推荐 {label}（实测 {:.0} Mbps · {:.1} ms）",
                        bw_mbps, winner.idle_rtt_ms
                    )
                }
            } else {
                format!("推荐 {label}（延迟 {:.1} ms）", winner.idle_rtt_ms)
            };
            (
                Some(winner.policy_id),
                Some(winner.channel_kind.clone()),
                reason,
            )
        }
        None => (None, None, "当前未探测到可达通道，请检查远端是否在线。".into()),
    };

    ChannelProbeReport {
        host_id: host_id.to_string(),
        high_spec_target,
        measured_at_unix_s: now_s,
        channels,
        recommended_policy_id,
        recommended_channel_kind,
        recommendation_reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{handle_host_connection, HostHooks, HostState};
    use std::sync::Arc;
    use tokio::sync::Mutex;

    struct ProbeTestHooks;
    impl HostHooks for ProbeTestHooks {
        fn verifies_video_profile(&self) -> bool {
            true
        }
    }

    #[test]
    fn scoring_avoids_low_latency_low_bandwidth_trap_in_favor_of_high_bandwidth_lan() {
        // 陷阱通道：Tailscale 延迟极低 3.5ms，但实际带宽被限到 18 Mbps
        let (trap_score, trap_flag) = score_channel_for_remote_desktop(
            3.5,
            26.0,
            18_000_000,
            DIRECT_PROTOCOL_CAP_BPS,
            false,
            false,
        );
        // 局域网通道：延迟 7.5ms（比上面略高 4ms），但实测带宽 460 Mbps 且无缓冲膨胀
        let (lan_score, lan_flag) = score_channel_for_remote_desktop(
            7.5,
            8.0,
            460_000_000,
            DIRECT_PROTOCOL_CAP_BPS,
            false,
            false,
        );
        assert!(trap_flag, "3.5ms / 18Mbps 应标记为低延迟窄带宽陷阱");
        assert!(!lan_flag, "7.5ms / 460Mbps 不应标记为窄带宽");
        assert!(
            lan_score > trap_score + 500.0,
            "高带宽 LAN ({lan_score}) 应大幅压倒低延迟窄带宽通道 ({trap_score})"
        );
    }

    #[test]
    fn scoring_prefers_lower_latency_when_both_channels_have_abundant_bandwidth() {
        let (ts_score, ts_trap) = score_channel_for_remote_desktop(
            3.5,
            4.0,
            480_000_000,
            DIRECT_PROTOCOL_CAP_BPS,
            false,
            true,
        );
        let (lan_score, lan_trap) = score_channel_for_remote_desktop(
            8.0,
            8.5,
            480_000_000,
            DIRECT_PROTOCOL_CAP_BPS,
            false,
            true,
        );
        assert!(!ts_trap && !lan_trap);
        assert!(
            ts_score > lan_score,
            "两者带宽均充裕时应优选更低延迟的通道 ({ts_score} > {lan_score})"
        );
    }

    #[tokio::test]
    async fn loopback_bandwidth_probe_measures_real_throughput_and_rtt() {
        let host_id = DeviceIdentity::generate();
        let ctrl_id = DeviceIdentity::generate();
        let host_ep = NnEndpoint::bind(&host_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();
        let mut hs = HostState::new(host_id.endpoint_id(), TrustStore::default());
        hs.hooks = Some(Arc::new(ProbeTestHooks));
        let host_state = Arc::new(Mutex::new(hs));
        let ticket = host_ep
            .issue_ticket(60, PermissionMask::VIEW)
            .unwrap();
        host_state.lock().await.tickets.register(ticket.clone());

        let hs_clone = Arc::clone(&host_state);
        let accept_ep = host_ep.endpoint().clone();
        let server = tokio::spawn(async move {
            let incoming = accept_ep.accept().await.unwrap();
            let conn = incoming.await.unwrap();
            let _ = handle_host_connection(conn, hs_clone).await;
        });

        let ctrl_ep = NnEndpoint::bind(&ctrl_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();
        let mut sess = ControllerSession::connect_with_ticket(
            &ctrl_ep,
            &ticket,
            "probe-test",
            PermissionMask::VIEW,
        )
        .await
        .unwrap();
        assert_eq!(sess.peer_minor, crate::proto::PROTOCOL_MINOR);

        let (bps, idle_rtt, loaded_rtt) = sess
            .run_bandwidth_probe_standalone(2 * 1024 * 1024, 300, None)
            .await
            .unwrap();
        assert!(bps > 5_000_000, "本机回环实测吞吐应大于 5 Mbps，实际 {bps} bps");
        assert!(idle_rtt >= 0.0 && loaded_rtt >= 0.0);

        // 验证静置低发送速率（396 Kbps）即使 app_limited=false 也绝不会误报低延迟窄带宽陷阱
        sess.apply_host_path_feedback(false, Some(6_460_896), 396_488, 5_491_761, 3.6, 3.1, 0.0, false);
        let idle_paths = sess.paths();
        let idle_sel = idle_paths.iter().find(|p| p.is_selected).unwrap();
        assert!(!idle_sel.bandwidth_measured, "静置低发送速率不应采纳 BBR 初始窗口为实测带宽");
        assert!(!idle_sel.is_low_bandwidth_trap, "静置连接绝不能误报低延迟窄带宽");

        // 验证真实视频负载下（tx=14 Mbps, BBR=16 Mbps, RTT=3.6ms）准确识别低延迟窄带宽陷阱
        sess.apply_host_path_feedback(false, Some(16_000_000), 14_000_000, 14_000_000, 3.6, 3.1, 0.0, false);
        let loaded_paths = sess.paths();
        let loaded_sel = loaded_paths.iter().find(|p| p.is_selected).unwrap();
        assert!(loaded_sel.bandwidth_measured, "真实负载下应采纳 Host BBR 实测带宽");
        assert!(loaded_sel.is_low_bandwidth_trap, "3.6ms / 16Mbps 应准确标记低延迟窄带宽陷阱");

        sess.conn.close(0u32.into(), b"done");
        let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
        ctrl_ep.close().await;
        host_ep.close().await;
    }

    #[test]
    fn policy_path_selector_isolates_public_p2p_and_avoids_ipv6_tailscale_bias() {
        use crate::transport::PolicyPathSelector;
        use iroh::endpoint::transports::Addr as IrohAddr;

        let lan = IrohAddr::Ip("192.168.10.20:54067".parse().unwrap());
        let ts_v4 = IrohAddr::Ip("100.64.10.20:54067".parse().unwrap());
        let ts_v6 = IrohAddr::Ip("[fd7a:115c:a1e0::1234]:54067".parse().unwrap());
        let pub_v6 = IrohAddr::Ip("[2606:4700:4700::1111]:61420".parse().unwrap());
        let pub_v4 = IrohAddr::Ip("1.1.1.1:59989".parse().unwrap());

        // PublicP2P 必须彻底拒选 LAN 和 Tailscale，仅允许公网 IP 与 Relay
        let pub_sel = PolicyPathSelector::new(NetworkPolicy::PublicP2P);
        assert!(pub_sel.classify_allowed(&lan).is_none());
        assert!(pub_sel.classify_allowed(&ts_v4).is_none());
        assert!(pub_sel.classify_allowed(&ts_v6).is_none());
        assert!(pub_sel.classify_allowed(&pub_v6).is_some());
        assert!(pub_sel.classify_allowed(&pub_v4).is_some());

        // Auto 模式下 LAN 优先于 Tailscale IPv4，Tailscale IPv4 优先于 Tailscale IPv6（不再被 -3ms IPv6 偏置反客为主）
        let auto_sel = PolicyPathSelector::new(NetworkPolicy::Auto);
        let (_, lan_bias) = auto_sel.classify_allowed(&lan).unwrap();
        let (_, tsv4_bias) = auto_sel.classify_allowed(&ts_v4).unwrap();
        let (_, tsv6_bias) = auto_sel.classify_allowed(&ts_v6).unwrap();
        assert!(lan_bias < tsv4_bias && tsv4_bias < tsv6_bias);

        // TailnetOnly 下 Tailscale IPv4 优先于 Tailscale IPv6，且拒绝 LAN 与公网
        let ts_sel = PolicyPathSelector::new(NetworkPolicy::TailnetOnly);
        assert!(ts_sel.classify_allowed(&lan).is_none());
        assert!(ts_sel.classify_allowed(&pub_v6).is_none());
        let (_, ts_only_v4) = ts_sel.classify_allowed(&ts_v4).unwrap();
        let (_, ts_only_v6) = ts_sel.classify_allowed(&ts_v6).unwrap();
        assert!(ts_only_v4 < ts_only_v6);
    }
}
