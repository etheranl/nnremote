//! 零外部依赖的本地局域网 + Tailscale 轻量点对点发现（`NND1`）。
//!
//! 设计目标与安全边界：
//! - 解决 `Auto` / `LanOnly` / `LanAndTailnet` / `TailnetOnly` 场景下，被控端重启换端口或 DHCP 换 IP 后
//!   `trust-store.json` 中缓存旧地址失效的问题，并同步返回实测 UDP 往返延迟供通道面板展示；
//! - **严格 Fail-Closed**：
//!   - `LoopbackOnly` 完全禁用本地发现（不绑定、不收发）；
//!   - `TailnetOnly` 仅在系统 Tailscale IPv4 网卡上单播查询/应答，绝不向 LAN 或公网发包；
//!   - `LanAndTailnet` 仅在允许的局域网私有网段（TTL=1 多播 `239.255.77.77:51888` + 定向子网广播）
//!     与 Tailscale 网卡上收发，严禁任何公网探测；
//!   - 应答内容仅包含私有局域网与 Tailscale IPv4 地址，且接收端强制用 `policy.is_ip_allowed()` 二次过滤；
//!   - 真正的设备身份仍由后续 Iroh TLS 1.3 Ed25519 握手与通道绑定证明校验，伪造发现包无法绕过鉴权。

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::{Duration, Instant};

use iroh::{Endpoint, EndpointId};
use rand::RngCore;
use tokio::net::UdpSocket;
use tokio::task::JoinHandle;
use tracing::{debug, trace, warn};

use crate::policy::{
    discover_bind_targets, extract_allowed_direct_addrs, is_lan_private_ip, is_tailscale_ip,
    InterfaceClass, NetworkPolicy,
};

/// 本地发现固定 UDP 端口（仅局域网单跳多播/广播与 Tailscale 内网单播）。
pub const NN_LAN_DISCOVERY_PORT: u16 = 51888;

/// 组织本地单跳多播组（RFC 2365 `239.255.0.0/16`，TTL=1 永不跨路由出公网）。
pub const NN_LAN_MULTICAST_V4: Ipv4Addr = Ipv4Addr::new(239, 255, 77, 77);

const MAGIC: &[u8; 4] = b"NND1";
const KIND_QUERY: u8 = 1;
const KIND_REPLY: u8 = 2;
const QUERY_LEN: usize = 4 + 1 + 32 + 8;
const REPLY_HEADER_LEN: usize = 4 + 1 + 32 + 8 + 1;
const MAX_REPLY_ADDRS: usize = 8;

/// 编码 45 字节 `NND1` 查询报文。
pub fn encode_query(target_id: &EndpointId, nonce: [u8; 8]) -> [u8; QUERY_LEN] {
    let mut out = [0u8; QUERY_LEN];
    out[0..4].copy_from_slice(MAGIC);
    out[4] = KIND_QUERY;
    out[5..37].copy_from_slice(target_id.as_bytes());
    out[37..45].copy_from_slice(&nonce);
    out
}

/// 解码 `NND1` 查询报文。
pub fn decode_query(buf: &[u8]) -> Option<(EndpointId, [u8; 8])> {
    if buf.len() != QUERY_LEN || &buf[0..4] != MAGIC || buf[4] != KIND_QUERY {
        return None;
    }
    let id_bytes: [u8; 32] = buf[5..37].try_into().ok()?;
    let target_id = EndpointId::from_bytes(&id_bytes).ok()?;
    let nonce: [u8; 8] = buf[37..45].try_into().ok()?;
    Some((target_id, nonce))
}

/// 编码 `NND1` 应答报文（最多携带 8 条私有 IPv4 + 端口）。
pub fn encode_reply(
    responder_id: &EndpointId,
    nonce: [u8; 8],
    addrs: &[SocketAddrV4],
) -> Vec<u8> {
    let count = addrs.len().min(MAX_REPLY_ADDRS);
    let mut out = Vec::with_capacity(REPLY_HEADER_LEN + count * 6);
    out.extend_from_slice(MAGIC);
    out.push(KIND_REPLY);
    out.extend_from_slice(responder_id.as_bytes());
    out.extend_from_slice(&nonce);
    out.push(count as u8);
    for sock in addrs.iter().take(count) {
        out.extend_from_slice(&sock.ip().octets());
        out.extend_from_slice(&sock.port().to_be_bytes());
    }
    out
}

/// 解码 `NND1` 应答报文并校验发送方 `EndpointId` 与 `nonce`。
pub fn decode_reply(
    buf: &[u8],
    expected_id: &EndpointId,
    expected_nonce: [u8; 8],
) -> Option<Vec<SocketAddrV4>> {
    if buf.len() < REPLY_HEADER_LEN || &buf[0..4] != MAGIC || buf[4] != KIND_REPLY {
        return None;
    }
    let id_bytes: [u8; 32] = buf[5..37].try_into().ok()?;
    if id_bytes != *expected_id.as_bytes() {
        return None;
    }
    if buf[37..45] != expected_nonce {
        return None;
    }
    let count = usize::from(buf[45]);
    if count > MAX_REPLY_ADDRS || buf.len() != REPLY_HEADER_LEN + count * 6 {
        return None;
    }
    let mut addrs = Vec::with_capacity(count);
    for idx in 0..count {
        let base = REPLY_HEADER_LEN + idx * 6;
        let ip = Ipv4Addr::new(buf[base], buf[base + 1], buf[base + 2], buf[base + 3]);
        let port = u16::from_be_bytes([buf[base + 4], buf[base + 5]]);
        if port == 0 || ip.is_unspecified() || ip.is_multicast() || ip.is_link_local() {
            continue;
        }
        let sock = SocketAddrV4::new(ip, port);
        if !addrs.contains(&sock) {
            addrs.push(sock);
        }
    }
    Some(addrs)
}

fn is_local_private_or_tailnet_v4(ip: Ipv4Addr) -> bool {
    let addr = IpAddr::V4(ip);
    is_tailscale_ip(addr) || is_lan_private_ip(addr)
}

/// 过滤发现结果：仅放行策略允许且属于局域网私网段或 Tailscale 的 IPv4 地址。
pub fn filter_discovered_addrs(
    policy: &NetworkPolicy,
    raw: &[SocketAddrV4],
) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for sock in raw {
        let ip = IpAddr::V4(*sock.ip());
        if sock.port() == 0
            || sock.ip().is_unspecified()
            || sock.ip().is_multicast()
            || sock.ip().is_link_local()
        {
            continue;
        }
        if !is_local_private_or_tailnet_v4(*sock.ip()) {
            continue;
        }
        if !policy.is_ip_allowed(ip) {
            continue;
        }
        let full = SocketAddr::V4(*sock);
        if !out.contains(&full) {
            out.push(full);
        }
    }
    out
}

/// 采集被控端当前允许对外通告的局域网 + Tailscale IPv4 监听地址（绝不泄露公网 IP）。
pub fn collect_local_advertised_v4_addrs(
    policy: &NetworkPolicy,
    endpoint: &Endpoint,
) -> Vec<SocketAddrV4> {
    let live_addr = endpoint.addr();
    let mut out: Vec<SocketAddrV4> = Vec::new();
    for sock in extract_allowed_direct_addrs(policy, &live_addr) {
        if let SocketAddr::V4(v4) = sock {
            if v4.port() > 0
                && !v4.ip().is_link_local()
                && !v4.ip().is_loopback()
                && is_local_private_or_tailnet_v4(*v4.ip())
                && !out.contains(&v4)
            {
                out.push(v4);
            }
        }
    }

    // 当端点以 `0.0.0.0:port` 绑定且系统刚完成接口枚举时，补充本地已激活的允许 IPv4 网卡 + 监听端口。
    let fallback_port = endpoint
        .bound_sockets()
        .iter()
        .find(|s| s.is_ipv4())
        .map(|s| s.port())
        .unwrap_or(0);
    if fallback_port > 0 {
        if let Ok(targets) = discover_bind_targets(policy) {
            for target in targets {
                if let IpAddr::V4(v4) = target.ip {
                    if !v4.is_link_local()
                        && !v4.is_loopback()
                        && is_local_private_or_tailnet_v4(v4)
                        && policy.is_ip_allowed(IpAddr::V4(v4))
                    {
                        let sock = SocketAddrV4::new(v4, fallback_port);
                        if !out.contains(&sock) {
                            out.push(sock);
                        }
                    }
                }
            }
        }
    }

    // 优先把 Tailscale 与主流家用/办公网段（192.168 / 10）排在前面，避免 Docker 桥接挤占前 8 条。
    out.sort_by_key(|s| {
        let ip = IpAddr::V4(*s.ip());
        if is_tailscale_ip(ip) {
            0u8
        } else {
            let [a, b, _, _] = s.ip().octets();
            if (a == 192 && b == 168) || a == 10 {
                1u8
            } else {
                2u8
            }
        }
    });
    out.truncate(MAX_REPLY_ADDRS);
    out
}

/// 在被控端启动轻量级 `NND1` 本地发现应答任务；端口冲突时优雅降级返回 `None`，绝不阻塞 Host 启动。
pub fn spawn_responder(
    endpoint: Endpoint,
    policy: NetworkPolicy,
    port: u16,
) -> Option<JoinHandle<()>> {
    if matches!(policy, NetworkPolicy::LoopbackOnly | NetworkPolicy::PublicP2P) || port == 0 {
        return None;
    }

    let sockets = bind_responder_sockets(&policy, port);
    if sockets.is_empty() {
        debug!(
            policy = policy.name(),
            port, "本地发现应答端口未绑定（可能被其他实例占用），继续正常运行"
        );
        return None;
    }

    let handle = tokio::spawn(async move {
        let mut tasks = Vec::with_capacity(sockets.len());
        for sock in sockets {
            let ep = endpoint.clone();
            let pol = policy.clone();
            tasks.push(tokio::spawn(async move {
                run_responder_socket(sock, ep, pol, false).await;
            }));
        }
        // 保持父任务存活；当父任务被 `abort()` 时依次清理所有监听子任务。
        struct AbortGuard(Vec<JoinHandle<()>>);
        impl Drop for AbortGuard {
            fn drop(&mut self) {
                for t in &self.0 {
                    t.abort();
                }
            }
        }
        let _guard = AbortGuard(tasks);
        std::future::pending::<()>().await;
    });

    Some(handle)
}

fn bind_responder_sockets(policy: &NetworkPolicy, port: u16) -> Vec<UdpSocket> {
    let mut out = Vec::new();
    match policy {
        NetworkPolicy::LoopbackOnly | NetworkPolicy::PublicP2P => return out,
        NetworkPolicy::TailnetOnly => {
            // 严格仅绑定 Tailscale IPv4 接口，零 LAN / 公网暴露。
            let Ok(targets) = discover_bind_targets(policy) else {
                return out;
            };
            for target in targets {
                if let IpAddr::V4(v4) = target.ip {
                    if let Ok(std_sock) = std::net::UdpSocket::bind(SocketAddrV4::new(v4, port)) {
                        let _ = std_sock.set_nonblocking(true);
                        if let Ok(sock) = UdpSocket::from_std(std_sock) {
                            out.push(sock);
                        }
                    }
                }
            }
        }
        NetworkPolicy::LanOnly
        | NetworkPolicy::LanAndTailnet
        | NetworkPolicy::Auto
        | NetworkPolicy::AllowSelfHostedWan { .. } => {
            // macOS / Linux / Windows 接收多播与子网广播需绑定 `0.0.0.0:port`，
            // 但仅在允许的 `LanPrivate` 网卡上加入多播组，且入站处理严格按 `policy.is_ip_allowed(src)` 丢弃越界源。
            match std::net::UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)) {
                Ok(std_sock) => {
                    let _ = std_sock.set_nonblocking(true);
                    let _ = std_sock.set_broadcast(true);
                    if let Ok(ifaces) = if_addrs::get_if_addrs() {
                        for iface in ifaces {
                            if let IpAddr::V4(v4) = iface.ip() {
                                if is_lan_private_ip(IpAddr::V4(v4)) {
                                    let _ = std_sock.join_multicast_v4(&NN_LAN_MULTICAST_V4, &v4);
                                }
                            }
                        }
                    }
                    if let Ok(sock) = UdpSocket::from_std(std_sock) {
                        out.push(sock);
                    }
                }
                Err(e) => {
                    warn!("绑定本地发现 UDP :{port} 失败（忽略降级）: {e}");
                }
            }
        }
    }
    out
}

async fn run_responder_socket(
    sock: UdpSocket,
    endpoint: Endpoint,
    policy: NetworkPolicy,
    allow_loopback_src: bool,
) {
    let my_id = endpoint.id();
    let mut buf = [0u8; 256];
    loop {
        let Ok((n, src)) = sock.recv_from(&mut buf).await else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let src_ok = policy.is_ip_allowed(src.ip())
            && (is_lan_private_ip(src.ip()) || is_tailscale_ip(src.ip()))
            || (allow_loopback_src && src.ip().is_loopback());
        if !src_ok {
            continue;
        }
        let Some((target_id, nonce)) = decode_query(&buf[..n]) else {
            continue;
        };
        if target_id != my_id {
            continue;
        }
        let addrs = collect_local_advertised_v4_addrs(&policy, &endpoint);
        if addrs.is_empty() {
            continue;
        }
        let reply = encode_reply(&my_id, nonce, &addrs);
        trace!(%src, count = addrs.len(), "应答本地发现查询");
        let _ = sock.send_to(&reply, src).await;
    }
}

struct ProbeSocket {
    sock: UdpSocket,
    targets: Vec<SocketAddr>,
}

fn build_probe_sockets(
    policy: &NetworkPolicy,
    cached_addrs: &[SocketAddr],
    port: u16,
) -> Vec<ProbeSocket> {
    if matches!(policy, NetworkPolicy::LoopbackOnly | NetworkPolicy::PublicP2P) || port == 0 {
        return Vec::new();
    }

    let allow_lan = !matches!(policy, NetworkPolicy::TailnetOnly);
    let allow_tailnet = !matches!(policy, NetworkPolicy::LanOnly);
    let cached_lan_v4: Vec<Ipv4Addr> = cached_addrs
        .iter()
        .filter_map(|s| match s.ip() {
            IpAddr::V4(v4) if is_lan_private_ip(IpAddr::V4(v4)) => Some(v4),
            _ => None,
        })
        .collect();
    let cached_tailnet_v4: Vec<Ipv4Addr> = cached_addrs
        .iter()
        .filter_map(|s| match s.ip() {
            IpAddr::V4(v4) if is_tailscale_ip(IpAddr::V4(v4)) => Some(v4),
            _ => None,
        })
        .collect();

    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };

    let mut probes = Vec::new();
    let mut seen_local_ips = Vec::new();

    for iface in ifaces {
        let if_addrs::IfAddr::V4(v4_if) = iface.addr else {
            continue;
        };
        let local_ip = v4_if.ip;
        if local_ip.is_unspecified()
            || local_ip.is_loopback()
            || local_ip.is_link_local()
            || local_ip.is_multicast()
            || seen_local_ips.contains(&local_ip)
        {
            continue;
        }
        let class = crate::policy::classify_ip(IpAddr::V4(local_ip));
        match class {
            InterfaceClass::LanPrivate if allow_lan => {
                seen_local_ips.push(local_ip);
                let Ok(std_sock) = std::net::UdpSocket::bind(SocketAddrV4::new(local_ip, 0)) else {
                    continue;
                };
                let _ = std_sock.set_nonblocking(true);
                let _ = std_sock.set_broadcast(true);
                let _ = std_sock.set_multicast_ttl_v4(1);
                let _ = std_sock.set_multicast_loop_v4(true);
                let Ok(sock) = UdpSocket::from_std(std_sock) else {
                    continue;
                };

                let mut targets = Vec::new();
                // 1. 局域网单跳多播组
                targets.push(SocketAddr::V4(SocketAddrV4::new(NN_LAN_MULTICAST_V4, port)));
                // 2. 该网卡的定向子网广播（绕过 VPN / Clash 虚拟网卡默认路由劫持）
                let mask_bits = u32::from(v4_if.netmask);
                if mask_bits != 0 && mask_bits != u32::MAX {
                    let bcast = Ipv4Addr::from(u32::from(local_ip) | !mask_bits);
                    if !bcast.is_unspecified() && bcast != local_ip {
                        let bcast_sock = SocketAddr::V4(SocketAddrV4::new(bcast, port));
                        if !targets.contains(&bcast_sock) {
                            targets.push(bcast_sock);
                        }
                    }
                    // 3. 缓存中同子网的 LAN 单播地址（即使路由器禁用组播/广播也可直接询问新端口）
                    let local_net = u32::from(local_ip) & mask_bits;
                    for &dst in &cached_lan_v4 {
                        if (u32::from(dst) & mask_bits) == local_net {
                            let u_sock = SocketAddr::V4(SocketAddrV4::new(dst, port));
                            if !targets.contains(&u_sock) {
                                targets.push(u_sock);
                            }
                        }
                    }
                }
                probes.push(ProbeSocket { sock, targets });
            }
            InterfaceClass::Tailnet if allow_tailnet => {
                if cached_tailnet_v4.is_empty() {
                    continue;
                }
                seen_local_ips.push(local_ip);
                let Ok(std_sock) = std::net::UdpSocket::bind(SocketAddrV4::new(local_ip, 0)) else {
                    continue;
                };
                let _ = std_sock.set_nonblocking(true);
                let Ok(sock) = UdpSocket::from_std(std_sock) else {
                    continue;
                };
                let mut targets = Vec::new();
                for &dst in &cached_tailnet_v4 {
                    let u_sock = SocketAddr::V4(SocketAddrV4::new(dst, port));
                    if !targets.contains(&u_sock) {
                        targets.push(u_sock);
                    }
                }
                if !targets.is_empty() {
                    probes.push(ProbeSocket { sock, targets });
                }
            }
            _ => {}
        }
    }

    probes
}

/// 控制端拨号前执行极速本地发现（局域网多播/子网广播 + Tailscale 单播询问最新端口）。
/// 本地发现探测结果：包含全部策略允许的直连地址，以及按真实应答源 IP 实测得到的往返延迟。
#[derive(Debug, Clone, Default)]
pub struct ProbedLocalPeer {
    pub addrs: Vec<SocketAddr>,
    /// 实际收到 `NND1` 应答的源 IP 对应地址及实测 RTT（毫秒）。
    pub measured_rtts: Vec<(SocketAddr, f64)>,
}

/// 并发探测本地局域网与 Tailscale 上的目标 Host，返回可用直连地址及真实测通延迟。
pub async fn probe_local_peer_with_rtt(
    target_id: EndpointId,
    cached_addrs: &[SocketAddr],
    policy: &NetworkPolicy,
    port: u16,
    timeout: Duration,
) -> ProbedLocalPeer {
    if matches!(policy, NetworkPolicy::LoopbackOnly | NetworkPolicy::PublicP2P)
        || port == 0
        || timeout.is_zero()
    {
        return ProbedLocalPeer::default();
    }

    let probes = build_probe_sockets(policy, cached_addrs, port);
    if probes.is_empty() {
        return ProbedLocalPeer::default();
    }

    let mut nonce = [0u8; 8];
    rand::rng().fill_bytes(&mut nonce);
    let packet = encode_query(&target_id, nonce);

    probe_with_sockets(probes, packet, target_id, nonce, policy, timeout).await
}

/// 并发探测本地局域网与 Tailscale 上的目标 Host（仅返回地址列表，兼容既有调用与测试）。
///
/// - 局域网 / Tailscale 命中时通常在 2–5ms 内即刻返回；
/// - 远端公网主机无本地应答时最多等待 `timeout`（默认 220ms）即返回空列表，不阻断公网 P2P/中继拨号；
/// - 返回地址全部经过 `policy.is_ip_allowed()` 严格过滤。
pub async fn probe_local_peer(
    target_id: EndpointId,
    cached_addrs: &[SocketAddr],
    policy: &NetworkPolicy,
    port: u16,
    timeout: Duration,
) -> Vec<SocketAddr> {
    probe_local_peer_with_rtt(target_id, cached_addrs, policy, port, timeout)
        .await
        .addrs
}

async fn probe_with_sockets(
    probes: Vec<ProbeSocket>,
    packet: [u8; QUERY_LEN],
    target_id: EndpointId,
    nonce: [u8; 8],
    policy: &NetworkPolicy,
    timeout: Duration,
) -> ProbedLocalPeer {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(Vec<SocketAddr>, Option<(SocketAddr, f64)>)>(16);
    let mut workers = Vec::with_capacity(probes.len());
    let resend_at = Duration::from_millis(80).min(timeout / 2);

    for probe in probes {
        let tx = tx.clone();
        let pol = policy.clone();
        workers.push(tokio::spawn(async move {
            let mut sent_at = Instant::now();
            for &dst in &probe.targets {
                let _ = probe.sock.send_to(&packet, dst).await;
            }
            let resend_sleep = tokio::time::sleep(resend_at);
            tokio::pin!(resend_sleep);
            let mut resent = false;
            let mut buf = [0u8; 512];
            loop {
                tokio::select! {
                    _ = &mut resend_sleep, if !resent => {
                        resent = true;
                        sent_at = Instant::now();
                        for &dst in &probe.targets {
                            let _ = probe.sock.send_to(&packet, dst).await;
                        }
                    }
                    res = probe.sock.recv_from(&mut buf) => {
                        let Ok((n, src)) = res else {
                            break;
                        };
                        let rtt_ms = sent_at.elapsed().as_secs_f64() * 1000.0;
                        if let Some(raw) = decode_reply(&buf[..n], &target_id, nonce) {
                            let filtered = filter_discovered_addrs(&pol, &raw);
                            if !filtered.is_empty() {
                                // 仅对真正回包源 IP 对应的地址记录实测 RTT，避免将跨网卡携带地址误标为测通。
                                let measured = filtered
                                    .iter()
                                    .find(|a| a.ip() == src.ip())
                                    .copied()
                                    .map(|a| (a, rtt_ms));
                                let _ = tx.send((filtered, measured)).await;
                            }
                        }
                    }
                }
            }
        }));
    }
    drop(tx);

    let deadline = Instant::now() + timeout;
    let mut discovered: Vec<SocketAddr> = Vec::new();
    let mut measured_rtts: Vec<(SocketAddr, f64)> = Vec::new();
    let mut grace_deadline: Option<Instant> = None;

    loop {
        let now = Instant::now();
        let effective_deadline = grace_deadline.map_or(deadline, |g| g.min(deadline));
        if now >= effective_deadline {
            break;
        }
        let remain = effective_deadline - now;
        match tokio::time::timeout(remain, rx.recv()).await {
            Ok(Some((batch, measured))) => {
                for addr in batch {
                    if !discovered.contains(&addr) {
                        discovered.push(addr);
                    }
                }
                if let Some((addr, rtt_ms)) = measured {
                    if let Some(existing) = measured_rtts.iter_mut().find(|(a, _)| *a == addr) {
                        if rtt_ms < existing.1 {
                            existing.1 = rtt_ms;
                        }
                    } else {
                        measured_rtts.push((addr, rtt_ms));
                    }
                }
                if grace_deadline.is_none() && !discovered.is_empty() {
                    // 收到首个本地应答后留 15ms 窗口合并双网卡（如同时命中 LAN 与 Tailscale）结果。
                    grace_deadline = Some(Instant::now() + Duration::from_millis(15));
                }
            }
            Ok(None) | Err(_) => break,
        }
    }

    for w in workers {
        w.abort();
    }

    ProbedLocalPeer {
        addrs: discovered,
        measured_rtts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::DeviceIdentity;

    #[test]
    fn query_and_reply_round_trip_and_reject_tampered() {
        let id = DeviceIdentity::generate().endpoint_id();
        let other = DeviceIdentity::generate().endpoint_id();
        let nonce = [1, 2, 3, 4, 5, 6, 7, 8];

        let q = encode_query(&id, nonce);
        assert_eq!(decode_query(&q), Some((id, nonce)));
        assert_eq!(decode_query(&q[..10]), None);

        let addrs = vec![
            SocketAddrV4::new(Ipv4Addr::new(192, 168, 31, 240), 56106),
            SocketAddrV4::new(Ipv4Addr::new(100, 94, 171, 79), 56106),
        ];
        let r = encode_reply(&id, nonce, &addrs);
        assert_eq!(decode_reply(&r, &id, nonce), Some(addrs.clone()));
        // 不同 EndpointId 或不同 nonce 必须被拒绝
        assert_eq!(decode_reply(&r, &other, nonce), None);
        assert_eq!(decode_reply(&r, &id, [9; 8]), None);
    }

    #[test]
    fn filter_discovered_addrs_enforces_fail_closed_policy() {
        let raw = vec![
            SocketAddrV4::new(Ipv4Addr::new(192, 168, 10, 20), 56106),
            SocketAddrV4::new(Ipv4Addr::new(100, 64, 10, 20), 56106),
            SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 56106),
            SocketAddrV4::new(Ipv4Addr::new(169, 254, 1, 2), 56106),
        ];

        // TailnetOnly 严禁放行 LAN 或公网 IP
        let ts = filter_discovered_addrs(&NetworkPolicy::TailnetOnly, &raw);
        assert_eq!(ts, vec!["100.64.10.20:56106".parse::<SocketAddr>().unwrap()]);

        // LanOnly 仅放行 LAN，严禁放行 Tailscale 或公网 IP
        let lan_only = filter_discovered_addrs(&NetworkPolicy::LanOnly, &raw);
        assert_eq!(lan_only, vec!["192.168.10.20:56106".parse::<SocketAddr>().unwrap()]);

        // LanAndTailnet 与 Auto 均严禁通过本地发现注入公网 IP
        let lan = filter_discovered_addrs(&NetworkPolicy::LanAndTailnet, &raw);
        assert_eq!(
            lan,
            vec![
                "192.168.10.20:56106".parse::<SocketAddr>().unwrap(),
                "100.64.10.20:56106".parse::<SocketAddr>().unwrap(),
            ]
        );
        let auto = filter_discovered_addrs(&NetworkPolicy::Auto, &raw);
        assert_eq!(auto, lan);

        // PublicP2P 与 LoopbackOnly 均严禁通过本地发现注入内网地址
        assert!(filter_discovered_addrs(&NetworkPolicy::PublicP2P, &raw).is_empty());
        assert!(filter_discovered_addrs(&NetworkPolicy::LoopbackOnly, &raw).is_empty());
    }

    #[tokio::test]
    async fn loopback_probe_exchanges_fresh_port_within_milliseconds() {
        let host_id = DeviceIdentity::generate().endpoint_id();
        let other_id = DeviceIdentity::generate().endpoint_id();
        let advertised = vec![
            SocketAddrV4::new(Ipv4Addr::new(100, 64, 10, 20), 56106),
            SocketAddrV4::new(Ipv4Addr::new(192, 168, 10, 20), 56106),
            SocketAddrV4::new(Ipv4Addr::new(1, 1, 1, 1), 56106),
        ];

        let responder_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let responder_port = responder_sock.local_addr().unwrap().port();

        let responder = tokio::spawn(async move {
            let mut buf = [0u8; 256];
            for _ in 0..2 {
                let Ok((n, src)) = responder_sock.recv_from(&mut buf).await else {
                    break;
                };
                if let Some((target, nonce)) = decode_query(&buf[..n]) {
                    if target == host_id {
                        let reply = encode_reply(&host_id, nonce, &advertised);
                        let _ = responder_sock.send_to(&reply, src).await;
                    }
                }
            }
        });

        // 1. 匹配 EndpointId：收到最新端口并剔除公网 1.1.1.1
        let client_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let nonce = [7u8; 8];
        let packet = encode_query(&host_id, nonce);
        let found = probe_with_sockets(
            vec![ProbeSocket {
                sock: client_sock,
                targets: vec![SocketAddr::V4(SocketAddrV4::new(
                    Ipv4Addr::LOCALHOST,
                    responder_port,
                ))],
            }],
            packet,
            host_id,
            nonce,
            &NetworkPolicy::LanAndTailnet,
            Duration::from_millis(250),
        )
        .await;
        assert_eq!(
            found.addrs,
            vec![
                "100.64.10.20:56106".parse::<SocketAddr>().unwrap(),
                "192.168.10.20:56106".parse::<SocketAddr>().unwrap(),
            ]
        );
        // 127.0.0.1 回环源 IP 不在 filtered 中，故不误记 LAN/Tailscale 实测 RTT
        assert!(found.measured_rtts.is_empty());

        // 2. 不匹配的 EndpointId：不应收到任何应答
        let client_sock2 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let nonce2 = [8u8; 8];
        let packet2 = encode_query(&other_id, nonce2);
        let not_found = probe_with_sockets(
            vec![ProbeSocket {
                sock: client_sock2,
                targets: vec![SocketAddr::V4(SocketAddrV4::new(
                    Ipv4Addr::LOCALHOST,
                    responder_port,
                ))],
            }],
            packet2,
            other_id,
            nonce2,
            &NetworkPolicy::LanAndTailnet,
            Duration::from_millis(90),
        )
        .await;
        assert!(not_found.addrs.is_empty());
        assert!(not_found.measured_rtts.is_empty());

        responder.abort();
    }
}
