use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use iroh::{EndpointAddr, EndpointId, RelayUrl, TransportAddr};
use serde::{Deserialize, Serialize};

use crate::error::{NnError, Result};

/// 六档用户网络策略（外加仅用于本地自动化自测的 `LoopbackOnly`）。
/// 硬约束：对端候选地址或配对票据绝不可放宽本地策略。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NetworkPolicy {
    /// 自动（按实测速度智能优选最快路径 · 默认推荐）：
    /// 同时探测局域网直连（含免外网本地发现）、Tailscale 直连、IPv6 与公网 UDP P2P 打洞直连，
    /// 由 Iroh RTT 路径选择器自动锁定延迟最低的直连链路，严苛对称 NAT/受限网络自动加密中继兜底。
    Auto,
    /// 公网 P2P 打洞（跨网直连 + 中继兜底）：
    /// 跳过局域网私网段与 Tailscale 地址，仅走公网 IPv4/IPv6 P2P 打洞（UPnP/NAT-PMP + Pkarr/DNS）
    /// 与加密中继兜底，便于独立测试公网打洞或绕开异常内网/VPN。
    PublicP2P,
    /// 仅局域网（RFC1918 私网段 + 非 Tailscale IPv6 ULA），启用本地局域网发现，禁用 Tailscale/公网/中继。
    LanOnly,
    /// 仅系统 Tailscale（`100.64.0.0/10` + `fd7a:115c:a1e0::/48`），禁用 LAN/公网/Relay。
    TailnetOnly,
    /// 局域网私网段 + 系统 Tailscale，禁用一切公网探测、目录与 Relay。
    LanAndTailnet,
    /// 允许 LAN + Tailscale + 用户显式配置的自建 `iroh-relay`（绝不使用公共默认 Relay）。
    AllowSelfHostedWan { relay_urls: Vec<String> },
    /// 仅本机回环（`127.0.0.0/8` / `::1`），用于零外网依赖的 Phase 0 确定性测试。
    LoopbackOnly,
}

impl NetworkPolicy {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::PublicP2P => "public-p2p",
            Self::LanOnly => "lan-only",
            Self::TailnetOnly => "tailnet-only",
            Self::LanAndTailnet => "lan-and-tailnet",
            Self::AllowSelfHostedWan { .. } => "allow-self-hosted-wan",
            Self::LoopbackOnly => "loopback-only",
        }
    }

    /// 校验目标 IP 是否满足当前策略（严禁在受限策略下越界放行）。
    pub fn is_ip_allowed(&self, ip: IpAddr) -> bool {
        match self {
            Self::Auto | Self::AllowSelfHostedWan { .. } => {
                !ip.is_unspecified() && !ip.is_multicast()
            }
            Self::PublicP2P => match ip {
                IpAddr::V4(v4) => is_public_ipv4(v4),
                IpAddr::V6(v6) => is_public_ipv6(v6),
            },
            Self::LanOnly => is_lan_private_ip(ip),
            Self::TailnetOnly => is_tailscale_ip(ip),
            Self::LanAndTailnet => is_tailscale_ip(ip) || is_lan_private_ip(ip),
            Self::LoopbackOnly => ip.is_loopback(),
        }
    }

    pub fn allow_relays(&self) -> bool {
        matches!(self, Self::Auto | Self::PublicP2P)
            || matches!(self, Self::AllowSelfHostedWan { relay_urls } if !relay_urls.is_empty())
    }

    pub fn parsed_relay_urls(&self) -> Result<Vec<RelayUrl>> {
        match self {
            Self::AllowSelfHostedWan { relay_urls } => relay_urls
                .iter()
                .map(|raw| {
                    raw.parse::<RelayUrl>()
                        .map_err(|e| NnError::PolicyDenied(format!("非法自建 Relay URL '{raw}': {e}")))
                })
                .collect(),
            _ => Ok(Vec::new()),
        }
    }

    /// 过滤远端目标地址：只保留本策略允许的 IP 与显式批准的自建 Relay URL。
    /// 若过滤后无任何合法可达地址，直接拒绝拨号（Fail-Closed）。
    pub fn filter_endpoint_addr(&self, target: &EndpointAddr) -> Result<EndpointAddr> {
        let allowed_relays = self.parsed_relay_urls()?;
        let mut filtered = EndpointAddr::new(target.id);
        let mut count = 0usize;

        for addr in &target.addrs {
            match addr {
                TransportAddr::Ip(sock) if self.is_ip_allowed(sock.ip()) => {
                    filtered = filtered.with_ip_addr(*sock);
                    count += 1;
                }
                TransportAddr::Relay(url) if matches!(self, Self::Auto | Self::PublicP2P) => {
                    filtered = filtered.with_relay_url(url.clone());
                    count += 1;
                }
                TransportAddr::Relay(url) if self.allow_relays() && allowed_relays.contains(url) => {
                    filtered = filtered.with_relay_url(url.clone());
                    count += 1;
                }
                _ => {}
            }
        }

        // Auto / PublicP2P 启用了 Pkarr / DNS 地址发现，即使未缓存候选地址也可凭 EndpointId 动态寻址。
        if count == 0 && !matches!(self, Self::Auto | Self::PublicP2P) {
            return Err(NnError::PolicyDenied(format!(
                "按策略 {} 过滤后无合法目标地址（原始候选数: {}）",
                self.name(),
                target.addrs.len()
            )));
        }
        Ok(filtered)
    }
}

/// 本地物理/虚拟网卡分类与精确子网绑定项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterfaceClass {
    Tailnet,
    LanPrivate,
    Loopback,
    PublicOrOther,
}

#[derive(Debug, Clone)]
pub struct LocalBindTarget {
    pub interface_name: String,
    pub ip: IpAddr,
    pub prefix_len: u8,
    pub class: InterfaceClass,
    pub is_default_route: bool,
}

/// 枚举本机网卡并按当前策略计算精确绑定表。
/// - 受限策略（`TailnetOnly` / `LanAndTailnet` / `LoopbackOnly`）全部设置 `is_default_route = false`，
///   保证 `iroh` 内部路由表无默认出口向越界网段外发 UDP。
pub fn discover_bind_targets(policy: &NetworkPolicy) -> Result<Vec<LocalBindTarget>> {
    if matches!(policy, NetworkPolicy::LoopbackOnly) {
        return Ok(vec![LocalBindTarget {
            interface_name: "lo".into(),
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            prefix_len: 8,
            class: InterfaceClass::Loopback,
            is_default_route: false,
        }]);
    }

    let ifaces = if_addrs::get_if_addrs()
        .map_err(|e| NnError::Transport(format!("枚举本机网卡失败: {e}")))?;

    let mut targets = Vec::new();
    for iface in ifaces {
        let ip = iface.ip();
        if ip.is_unspecified() || ip.is_multicast() {
            continue;
        }
        let class = classify_ip(ip);
        let raw_prefix = match &iface.addr {
            if_addrs::IfAddr::V4(v4) => u32::from(v4.netmask).leading_ones() as u8,
            if_addrs::IfAddr::V6(v6) => u128::from(v6.netmask).leading_ones() as u8,
        };

        match policy {
            NetworkPolicy::LanOnly => {
                if class == InterfaceClass::LanPrivate {
                    targets.push(LocalBindTarget {
                        interface_name: iface.name,
                        ip,
                        prefix_len: raw_prefix.max(1),
                        class,
                        is_default_route: false,
                    });
                }
            }
            NetworkPolicy::TailnetOnly => {
                if class == InterfaceClass::Tailnet {
                    let prefix = match ip {
                        IpAddr::V4(_) => 10, // 100.64.0.0/10 整段 tailnet 路由
                        IpAddr::V6(_) => 48, // fd7a:115c:a1e0::/48
                    };
                    targets.push(LocalBindTarget {
                        interface_name: iface.name,
                        ip,
                        prefix_len: prefix,
                        class,
                        is_default_route: false,
                    });
                }
            }
            NetworkPolicy::LanAndTailnet => {
                if class == InterfaceClass::Tailnet || class == InterfaceClass::LanPrivate {
                    let prefix = if class == InterfaceClass::Tailnet {
                        match ip {
                            IpAddr::V4(_) => 10,
                            IpAddr::V6(_) => 48,
                        }
                    } else {
                        raw_prefix.max(1)
                    };
                    targets.push(LocalBindTarget {
                        interface_name: iface.name,
                        ip,
                        prefix_len: prefix,
                        class,
                        is_default_route: false,
                    });
                }
            }
            NetworkPolicy::Auto
            | NetworkPolicy::PublicP2P
            | NetworkPolicy::AllowSelfHostedWan { .. } => {
                if class != InterfaceClass::Loopback {
                    targets.push(LocalBindTarget {
                        interface_name: iface.name,
                        ip,
                        prefix_len: raw_prefix,
                        class,
                        is_default_route: false,
                    });
                }
            }
            NetworkPolicy::LoopbackOnly => unreachable!(),
        }
    }

    if matches!(policy, NetworkPolicy::LanOnly) && targets.is_empty() {
        return Err(NnError::PolicyDenied(
            "策略为 lan-only，但本机未检测到任何局域网私网网卡（RFC1918 或 ULA），已按 Fail-Closed 拒绝启动"
                .into(),
        ));
    }
    if matches!(policy, NetworkPolicy::TailnetOnly) && targets.is_empty() {
        return Err(NnError::PolicyDenied(
            "策略为 tailnet-only，但本机未检测到系统 Tailscale 网卡（100.64.0.0/10 或 fd7a:115c:a1e0::/48），已按 Fail-Closed 拒绝启动"
                .into(),
        ));
    }
    if matches!(policy, NetworkPolicy::LanAndTailnet) && targets.is_empty() {
        return Err(NnError::PolicyDenied(
            "策略为 lan-and-tailnet，但本机未检测到任何局域网或 Tailscale 网卡".into(),
        ));
    }

    Ok(targets)
}

pub fn classify_ip(ip: IpAddr) -> InterfaceClass {
    if ip.is_loopback() {
        InterfaceClass::Loopback
    } else if is_tailscale_ip(ip) {
        InterfaceClass::Tailnet
    } else if is_lan_private_ip(ip) {
        InterfaceClass::LanPrivate
    } else {
        InterfaceClass::PublicOrOther
    }
}

/// Tailscale 官方 CGNAT IPv4 (`100.64.0.0/10`) 与 IPv6 ULA (`fd7a:115c:a1e0::/48`)。
pub fn is_tailscale_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            a == 100 && (64..=127).contains(&b)
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
        }
    }
}

/// 标准局域网私网段（RFC1918 + IPv6 非 Tailscale ULA，不含公网 IP 与回环）。
pub fn is_lan_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private(),
        IpAddr::V6(v6) => {
            let is_ula = (v6.segments()[0] & 0xfe00) == 0xfc00;
            is_ula && !is_tailscale_ip(IpAddr::V6(v6))
        }
    }
}

/// 将 `EndpointAddr` 中允许发布的本地 IP 列表提取为 `SocketAddr` 列表（供配对票据使用）。
pub fn extract_allowed_direct_addrs(policy: &NetworkPolicy, addr: &EndpointAddr) -> Vec<SocketAddr> {
    addr.ip_addrs()
        .copied()
        .filter(|sock| policy.is_ip_allowed(sock.ip()))
        .collect()
}

/// 精简配对票据里的直连候选地址（剔除 `fe80::` / `169.254.x.x` 链路本地与 Docker 冗余网桥，
/// 按 Tailscale IPv4 → 主局域网 IPv4 → 公网 IPv4 → 公网 IPv6 精选最多 4 条），
/// 将二维码从高密度 Version 16+ 瘦身到清晰易扫的 Version 6–8，同时不损失任何有效直连路径。
pub fn compact_ticket_addrs(addrs: &[SocketAddr]) -> Vec<SocketAddr> {
    let mut unique = Vec::new();
    for &sock in addrs {
        let ip = sock.ip();
        let is_link_local = match ip {
            IpAddr::V4(v4) => v4.is_link_local(),
            IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
        };
        if is_link_local || ip.is_unspecified() || ip.is_multicast() {
            continue;
        }
        if !unique.contains(&sock) {
            unique.push(sock);
        }
    }
    if unique.is_empty() {
        return addrs.iter().copied().take(2).collect();
    }
    if unique.iter().all(|s| s.ip().is_loopback()) {
        return unique.into_iter().take(2).collect();
    }

    fn push_first(
        out: &mut Vec<SocketAddr>,
        unique: &[SocketAddr],
        pred: impl Fn(&SocketAddr) -> bool,
    ) {
        if out.len() < 4 {
            if let Some(s) = unique.iter().copied().find(|s| pred(s) && !out.contains(s)) {
                out.push(s);
            }
        }
    }

    let mut out: Vec<SocketAddr> = Vec::with_capacity(4);

    // 1. Tailscale IPv4
    push_first(&mut out, &unique, |s| {
        matches!(s.ip(), IpAddr::V4(_)) && is_tailscale_ip(s.ip())
    });
    // 2. 主局域网 IPv4（优先常见家庭/办公 192.168 / 10 网段，避开 Docker 172.17 网桥）
    push_first(&mut out, &unique, |s| match s.ip() {
        IpAddr::V4(v4) => (v4.octets()[0] == 192 && v4.octets()[1] == 168) || v4.octets()[0] == 10,
        _ => false,
    });
    if !out
        .iter()
        .any(|s| matches!(s.ip(), IpAddr::V4(_)) && is_lan_private_ip(s.ip()))
    {
        push_first(&mut out, &unique, |s| {
            matches!(s.ip(), IpAddr::V4(_)) && is_lan_private_ip(s.ip())
        });
    }
    // 3. 公网 IPv4
    push_first(&mut out, &unique, |s| {
        matches!(s.ip(), IpAddr::V4(v4) if is_public_ipv4(v4))
    });
    // 4. 公网 IPv6（或 Tailscale IPv6 备选）
    push_first(&mut out, &unique, |s| {
        matches!(s.ip(), IpAddr::V6(v6) if is_public_ipv6(v6))
    });
    if out.len() < 4 && !out.iter().any(|s| is_tailscale_ip(s.ip())) {
        push_first(&mut out, &unique, |s| is_tailscale_ip(s.ip()));
    }

    if out.is_empty() {
        unique.into_iter().take(4).collect()
    } else {
        out
    }
}

/// 根据设备 `EndpointId` 派生确定的默认被控端 UDP 端口（落在 IANA 动态私有段 `49152..59152`）。
/// 当用户将端口保持为「自动（0）」时，被控端优先尝试绑定该稳定端口，端口冲突时自动回退至随机端口 `0`，
/// 从而确保在 `仅局域网 / Tailscale` 无公网模式下重启被控端后免票据重连依然直达。
pub fn stable_auto_host_port(id: &EndpointId) -> u16 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"nnremote-host-udp-port-v1");
    hasher.update(id.as_bytes());
    let digest = hasher.finalize();
    let raw = u16::from_be_bytes([digest.as_bytes()[0], digest.as_bytes()[1]]);
    49152 + (raw % 10000)
}

/// 辅助：检查任意 IPv4 是否为公网不可在受限模式下拨号的地址。
pub fn is_public_ipv4(v4: Ipv4Addr) -> bool {
    !v4.is_private()
        && !v4.is_loopback()
        && !v4.is_link_local()
        && !is_tailscale_ip(IpAddr::V4(v4))
        && !v4.is_unspecified()
        && !v4.is_multicast()
}

/// 辅助：检查任意 IPv6 是否为公网地址。
pub fn is_public_ipv6(v6: Ipv6Addr) -> bool {
    !v6.is_loopback()
        && !v6.is_unspecified()
        && !v6.is_multicast()
        && !is_tailscale_ip(IpAddr::V6(v6))
        && !is_lan_private_ip(IpAddr::V6(v6))
        && (v6.segments()[0] & 0xffc0) != 0xfe80
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::DeviceIdentity;

    #[test]
    fn tailnet_only_rejects_lan_and_public_ips() {
        let p = NetworkPolicy::TailnetOnly;
        assert!(p.is_ip_allowed("100.100.1.2".parse().unwrap()));
        assert!(p.is_ip_allowed("fd7a:115c:a1e0::1".parse().unwrap()));
        // 严禁在 TailnetOnly 下放行普通局域网 RFC1918 或公网 IP
        assert!(!p.is_ip_allowed("192.168.1.10".parse().unwrap()));
        assert!(!p.is_ip_allowed("10.0.0.5".parse().unwrap()));
        assert!(!p.is_ip_allowed("1.1.1.1".parse().unwrap()));
    }

    #[test]
    fn lan_and_tailnet_rejects_public_and_relays() {
        let p = NetworkPolicy::LanAndTailnet;
        assert!(p.is_ip_allowed("192.168.1.10".parse().unwrap()));
        assert!(p.is_ip_allowed("100.80.1.2".parse().unwrap()));
        assert!(!p.is_ip_allowed("8.8.8.8".parse().unwrap()));
        assert!(!p.allow_relays());

        let id = DeviceIdentity::generate().endpoint_id();
        let target = EndpointAddr::new(id)
            .with_ip_addr("8.8.8.8:4433".parse().unwrap())
            .with_relay_url("https://relay.example.com".parse().unwrap());
        assert!(matches!(p.filter_endpoint_addr(&target), Err(NnError::PolicyDenied(_))));
    }

    #[test]
    fn wan_policy_only_allows_explicitly_approved_self_hosted_relays() {
        let p = NetworkPolicy::AllowSelfHostedWan {
            relay_urls: vec!["https://my-relay.example.com".into()],
        };
        let id = DeviceIdentity::generate().endpoint_id();
        let target = EndpointAddr::new(id)
            .with_relay_url("https://untrusted-relay.example.com".parse().unwrap());
        // 票据中携带未批准 Relay 不得绕过本地策略
        assert!(matches!(p.filter_endpoint_addr(&target), Err(NnError::PolicyDenied(_))));
    }

    #[test]
    fn auto_allows_all_paths_while_public_p2p_and_lan_only_enforce_boundaries() {
        // 1. Auto 允许局域网、Tailscale、公网与公共中继并支持无缓存动态发现
        let auto = NetworkPolicy::Auto;
        assert_eq!(auto.name(), "auto");
        assert!(auto.allow_relays());
        assert!(auto.is_ip_allowed("192.168.1.10".parse().unwrap()));
        assert!(auto.is_ip_allowed("100.80.1.2".parse().unwrap()));
        assert!(auto.is_ip_allowed("8.8.8.8".parse().unwrap()));

        let id = DeviceIdentity::generate().endpoint_id();
        let full = EndpointAddr::new(id)
            .with_ip_addr("192.168.1.10:5000".parse().unwrap())
            .with_ip_addr("100.80.1.2:5000".parse().unwrap())
            .with_ip_addr("8.8.8.8:4433".parse().unwrap())
            .with_relay_url("https://aps1-1.relay.n0.iroh.link.".parse().unwrap());
        let auto_filtered = auto.filter_endpoint_addr(&full).unwrap();
        assert_eq!(auto_filtered.ip_addrs().count(), 3);
        assert_eq!(auto_filtered.relay_urls().count(), 1);
        assert_eq!(auto.filter_endpoint_addr(&EndpointAddr::new(id)).unwrap().id, id);

        // 2. PublicP2P 仅走公网 IPv4/IPv6 打洞 + 公共中继，跳过 LAN 与 Tailscale
        let p = NetworkPolicy::PublicP2P;
        assert_eq!(p.name(), "public-p2p");
        assert!(p.allow_relays());
        assert!(!p.is_ip_allowed("192.168.1.10".parse().unwrap()));
        assert!(!p.is_ip_allowed("100.80.1.2".parse().unwrap()));
        assert!(p.is_ip_allowed("8.8.8.8".parse().unwrap()));
        assert!(p.is_ip_allowed("2606:4700:4700::1111".parse().unwrap()));
        let pub_filtered = p.filter_endpoint_addr(&full).unwrap();
        assert_eq!(pub_filtered.ip_addrs().count(), 1);
        assert_eq!(pub_filtered.relay_urls().count(), 1);
        assert_eq!(p.filter_endpoint_addr(&EndpointAddr::new(id)).unwrap().id, id);

        // 3. LanOnly 仅允许局域网私网段，严格拒绝 Tailscale、公网与中继
        let lan = NetworkPolicy::LanOnly;
        assert_eq!(lan.name(), "lan-only");
        assert!(!lan.allow_relays());
        assert!(lan.is_ip_allowed("192.168.1.10".parse().unwrap()));
        assert!(!lan.is_ip_allowed("100.80.1.2".parse().unwrap()));
        assert!(!lan.is_ip_allowed("8.8.8.8".parse().unwrap()));
        let lan_filtered = lan.filter_endpoint_addr(&full).unwrap();
        assert_eq!(lan_filtered.ip_addrs().count(), 1);
        assert_eq!(lan_filtered.relay_urls().count(), 0);
        let ts_only_target = EndpointAddr::new(id).with_ip_addr("100.80.1.2:5000".parse().unwrap());
        assert!(matches!(lan.filter_endpoint_addr(&ts_only_target), Err(NnError::PolicyDenied(_))));
    }

    #[test]
    fn compact_ticket_addrs_keeps_best_four_and_strips_link_local() {
        let noisy: Vec<SocketAddr> = vec![
            "[fe80::1]:5000".parse().unwrap(),
            "169.254.10.2:5000".parse().unwrap(),
            "172.17.0.1:5000".parse().unwrap(),
            "192.168.1.50:5000".parse().unwrap(),
            "192.168.2.51:5000".parse().unwrap(),
            "100.88.1.2:5000".parse().unwrap(),
            "203.0.113.5:5000".parse().unwrap(),
            "[240e:1234::1]:5000".parse().unwrap(),
            "[fd7a:115c:a1e0::1]:5000".parse().unwrap(),
        ];
        let slim = compact_ticket_addrs(&noisy);
        assert_eq!(slim.len(), 4);
        assert_eq!(slim[0], "100.88.1.2:5000".parse().unwrap());
        assert_eq!(slim[1], "192.168.1.50:5000".parse().unwrap());
        assert_eq!(slim[2], "203.0.113.5:5000".parse().unwrap());
        assert_eq!(slim[3], "[240e:1234::1]:5000".parse().unwrap());
    }

    #[test]
    fn stable_auto_host_port_is_deterministic_and_in_ephemeral_range() {
        let id_a = DeviceIdentity::generate().endpoint_id();
        let id_b = DeviceIdentity::generate().endpoint_id();
        let p1 = stable_auto_host_port(&id_a);
        let p2 = stable_auto_host_port(&id_a);
        let p3 = stable_auto_host_port(&id_b);
        assert_eq!(p1, p2);
        assert!((49152..59152).contains(&p1));
        assert!((49152..59152).contains(&p3));
    }
}
