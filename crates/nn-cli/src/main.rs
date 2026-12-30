use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use iroh::{EndpointAddr, EndpointId};
use nn_core::{
    discover_bind_targets, encode_au_to_fec_datagrams, fec_decode_block, fec_encode_block,
    handle_host_connection, receive_video_segment_body, AbrController, AbrObservation,
    CongestionMode,
    ControllerSession, DeviceIdentity, EncodedAccessUnit, FecFrameReassembler, FrameKind,
    HostHooks, HostState, InputAction, NetworkPolicy, NnEndpoint, PairingTicket, PermissionMask,
    TrustStore, VideoCodec, VideoReceiverHub, DEFAULT_FEC_SHARD_BYTES,
};
use tokio::sync::Mutex;
use tracing::{error, info};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum PolicyArg {
    /// 自动（按速度优选局域网 / Tailscale / IPv6 / 公网 P2P 打洞，严苛 NAT 加密中继兜底）
    Auto,
    /// 公网 P2P 打洞（跨网公网 IPv4/IPv6 直连 + 中继兜底，跳过局域网与 Tailscale）
    PublicP2p,
    /// 仅局域网私网段（禁用 Tailscale、公网与中继）
    LanOnly,
    /// 仅系统 Tailscale（100.64.0.0/10 + fd7a:115c:a1e0::/48）
    TailnetOnly,
    /// 局域网私网 + 系统 Tailscale（禁止一切公网与中继）
    LanAndTailnet,
    /// 允许 LAN + Tailscale + 显式自建 iroh-relay
    Wan,
    /// 仅本机回环（本地自测）
    Loopback,
}

impl PolicyArg {
    fn into_policy(self, relays: Vec<String>) -> NetworkPolicy {
        match self {
            Self::Auto => NetworkPolicy::Auto,
            Self::PublicP2p => NetworkPolicy::PublicP2P,
            Self::LanOnly => NetworkPolicy::LanOnly,
            Self::TailnetOnly => NetworkPolicy::TailnetOnly,
            Self::LanAndTailnet => NetworkPolicy::LanAndTailnet,
            Self::Wan => NetworkPolicy::AllowSelfHostedWan { relay_urls: relays },
            Self::Loopback => NetworkPolicy::LoopbackOnly,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CongestionArg {
    Cubic,
    Bbr3,
}

impl From<CongestionArg> for CongestionMode {
    fn from(value: CongestionArg) -> Self {
        match value {
            CongestionArg::Cubic => CongestionMode::Cubic,
            CongestionArg::Bbr3 => CongestionMode::Bbr3,
        }
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "nn-cli",
    about = "nnremote Phase 0 诊断、配对、三网策略与延迟基线验证工具"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// 初始化并打印本机持久化 32 字节 Ed25519 EndpointId
    Id {
        #[arg(long, default_value = ".nnremote-dev/default")]
        data_dir: PathBuf,
    },
    /// 枚举本机网卡并按策略打印精确受限绑定方案（不启动网络）
    Interfaces {
        #[arg(long, value_enum, default_value = "lan-and-tailnet")]
        policy: PolicyArg,
        #[arg(long = "relay")]
        relays: Vec<String>,
    },
    /// 启动 Host 监听，可选签发一次性带外配对票据（nnr1:...）
    Host {
        #[arg(long, default_value = ".nnremote-dev/host")]
        data_dir: PathBuf,
        #[arg(long, value_enum, default_value = "public-p2p")]
        policy: PolicyArg,
        #[arg(long = "relay")]
        relays: Vec<String>,
        /// 可选固定 UDP 监听端口（0 = 自动分配；非零如 8000 便于路由器端口转发直连）
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// 是否签发一张一次性邀请票据并输出到标准输出
        #[arg(long, default_value_t = true)]
        emit_ticket: bool,
        /// 票据有效期（秒）
        #[arg(long, default_value_t = 300)]
        ticket_ttl_secs: u64,
        /// 仅授予只读观看权限（拒绝输入租约与键鼠注入）
        #[arg(long, default_value_t = false)]
        read_only: bool,
    },
    /// 作为 Controller 连接 Host（支持一次性票据首连或持久化 EndpointId 重连）
    Connect {
        #[arg(long, default_value = ".nnremote-dev/controller")]
        data_dir: PathBuf,
        #[arg(long, value_enum, default_value = "public-p2p")]
        policy: PolicyArg,
        #[arg(long = "relay")]
        relays: Vec<String>,
        /// 一次性带外邀请票据（nnr1:...）
        #[arg(long)]
        ticket: Option<String>,
        /// 已配对 Host 的完整 EndpointId（免票据重连模式）
        #[arg(long)]
        peer: Option<String>,
        /// 重连模式下的目标直连地址（可多次传入）
        #[arg(long = "addr")]
        addrs: Vec<SocketAddr>,
        /// 控制端设备名称
        #[arg(long, default_value = "nn-cli-controller")]
        label: String,
        /// 发送 Ping 次数并输出 p50/p95/p99 延迟统计
        #[arg(long, default_value_t = 10)]
        ping_count: u64,
        /// 测试申请单桌面 InputLease 与发送 1 条模拟按键事件
        #[arg(long, default_value_t = false)]
        try_input: bool,
    },
    /// 撤销指定控制端的入站授权
    Revoke {
        #[arg(long, default_value = ".nnremote-dev/host")]
        data_dir: PathBuf,
        #[arg(long)]
        controller: String,
    },
    /// 运行 Phase 0 D1+D2 本地端到端自检（单进程双端真 QUIC 握手与全套安全负例）
    SelfTest,
    /// 运行 Phase 0 D3 并发闭合 GOP 视频分段 + RESET_STREAM + 控制面输入回显基准
    BenchD3 {
        #[arg(long, value_enum, default_value = "bbr3")]
        congestion: CongestionArg,
        #[arg(long, default_value_t = 2)]
        windows: u8,
        #[arg(long, default_value_t = 5)]
        segments: u32,
        #[arg(long, default_value_t = 12)]
        frames: u32,
        #[arg(long, default_value_t = 32)]
        frame_kb: u32,
        #[arg(long, default_value_t = 30)]
        pings: u64,
        #[arg(long, default_value_t = true)]
        inject_reset: bool,
    },
    /// 实测连接建连、旧 JSON RPC 输入 vs 新 Datagram/二进制极速输入吞吐与主线程阻塞对比、无锁视频广播性能
    BenchPerf {
        #[arg(long, default_value_t = 500)]
        rpc_count: u64,
        #[arg(long, default_value_t = 5000)]
        fast_count: u64,
    },
    /// 实测弱网 GF(256) Cauchy RS-FEC 编解码吞吐、5%/10%/20% 丢包 0-RTT 恢复率与 Trendline ABR 调码率轨迹
    BenchFec {
        #[arg(long, default_value_t = 200)]
        frames: u32,
        #[arg(long, default_value_t = 24)]
        frame_kb: usize,
    },
}

fn parse_log_level(default: tracing::level_filters::LevelFilter) -> tracing::level_filters::LevelFilter {
    let Ok(raw) = std::env::var("RUST_LOG") else {
        return default;
    };
    let mut best: Option<tracing::level_filters::LevelFilter> = None;
    for part in raw.split(',') {
        let token = part.rsplit('=').next().unwrap_or(part).trim();
        let lvl = match token.to_ascii_lowercase().as_str() {
            "off" => Some(tracing::level_filters::LevelFilter::OFF),
            "error" => Some(tracing::level_filters::LevelFilter::ERROR),
            "warn" => Some(tracing::level_filters::LevelFilter::WARN),
            "info" => Some(tracing::level_filters::LevelFilter::INFO),
            "debug" => Some(tracing::level_filters::LevelFilter::DEBUG),
            "trace" => Some(tracing::level_filters::LevelFilter::TRACE),
            _ => None,
        };
        if let Some(l) = lvl {
            best = Some(match best {
                Some(prev) => prev.max(l),
                None => l,
            });
        }
    }
    best.unwrap_or(default)
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(parse_log_level(tracing::level_filters::LevelFilter::INFO))
        .init();

    let cli = Cli::parse();
    match cli.cmd {
        Command::Id { data_dir } => {
            let id = DeviceIdentity::load_or_create(&data_dir)?;
            println!("data_dir    : {}", data_dir.display());
            println!("endpoint_id : {}", id.endpoint_id());
        }
        Command::Interfaces { policy, relays } => {
            let pol = policy.into_policy(relays);
            println!("policy: {}", pol.name());
            match discover_bind_targets(&pol) {
                Ok(targets) => {
                    for t in targets {
                        println!(
                            "  - {:<12} {:<40} /{:<3} class={:?} default_route={}",
                            t.interface_name, t.ip, t.prefix_len, t.class, t.is_default_route
                        );
                    }
                }
                Err(e) => {
                    println!("  [Fail-Closed] {e}");
                }
            }
        }
        Command::Host {
            data_dir,
            policy,
            relays,
            port,
            emit_ticket,
            ticket_ttl_secs,
            read_only,
        } => {
            let pol = policy.into_policy(relays);
            let identity = DeviceIdentity::load_or_create(&data_dir)?;
            let trust = TrustStore::load_or_default(&data_dir)?;
            let ep = NnEndpoint::bind_with_port(&identity, pol, port).await?;
            let diag = ep.nat_diagnostics(None);

            println!("=== nnremote Host 已启动 ===");
            println!("endpoint_id : {}", ep.id());
            println!("policy      : {}", ep.policy().name());
            println!(
                "udp_port    : {} (portmapper/UPnP={})",
                diag.local_udp_port, diag.portmapper_enabled
            );
            println!(
                "nat_diag    : {} (udp_v4={}, udp_v6={}, symmetric_nat={:?}, global_v4={:?})",
                diag.diag_code, diag.udp_v4, diag.udp_v6, diag.symmetric_nat, diag.global_v4
            );
            println!("direct_addrs: {:?}", ep.allowed_direct_addrs());

            let state = Arc::new(Mutex::new(HostState::new(ep.id(), trust)));
            if emit_ticket {
                let perms = if read_only {
                    PermissionMask::READ_ONLY
                } else {
                    PermissionMask::FULL_CONTROL
                };
                let ticket = ep.issue_ticket(ticket_ttl_secs, perms)?;
                let encoded = ticket.encode()?;
                state.lock().await.tickets.register(ticket);
                println!("one_time_ticket ({}s, {:?}):", ticket_ttl_secs, perms);
                println!("{encoded}");
            }

            let data_dir_save = data_dir.clone();
            while let Some(incoming) = ep.endpoint().accept().await {
                let st = Arc::clone(&state);
                let save_dir = data_dir_save.clone();
                tokio::spawn(async move {
                    match incoming.await {
                        Ok(conn) => {
                            let peer = conn.remote_id();
                            info!(%peer, "收到入站 QUIC 连接");
                            match handle_host_connection(conn, Arc::clone(&st)).await {
                                Ok(()) => {
                                    let trust_snapshot = st.lock().await.trust.clone();
                                    if let Err(e) = trust_snapshot.save(&save_dir) {
                                        error!("保存 trust-store 失败: {e}");
                                    }
                                }
                                Err(e) => error!(%peer, "会话拒绝或中断: {e}"),
                            }
                        }
                        Err(e) => error!("接受连接失败: {e}"),
                    }
                });
            }
        }
        Command::Connect {
            data_dir,
            policy,
            relays,
            ticket,
            peer,
            addrs,
            label,
            ping_count,
            try_input,
        } => {
            let pol = policy.into_policy(relays.clone());
            let identity = DeviceIdentity::load_or_create(&data_dir)?;
            let mut trust = TrustStore::load_or_default(&data_dir)?;
            let ep = NnEndpoint::bind(&identity, pol).await?;

            let mut session = if let Some(raw_ticket) = ticket {
                let parsed = PairingTicket::decode(&raw_ticket)?;
                let sess = ControllerSession::connect_with_ticket(
                    &ep,
                    &parsed,
                    label,
                    PermissionMask::FULL_CONTROL,
                )
                .await?;
                let host_id = parsed.host_endpoint_id()?;
                trust.upsert_known_host(
                    host_id,
                    "paired-host",
                    parsed.direct_addrs,
                    parsed.relay_urls,
                );
                trust.save(&data_dir)?;
                sess
            } else if let Some(peer_str) = peer {
                let host_id: EndpointId = peer_str.parse().context("解析 --peer EndpointId 失败")?;
                let mut target = EndpointAddr::new(host_id);
                if addrs.is_empty() {
                    if let Some(known) = trust.get_known_host(&host_id) {
                        for a in &known.direct_addrs {
                            target = target.with_ip_addr(*a);
                        }
                        for r in &known.relay_urls {
                            if let Ok(u) = r.parse() {
                                target = target.with_relay_url(u);
                            }
                        }
                    }
                } else {
                    for a in addrs {
                        target = target.with_ip_addr(a);
                    }
                }
                for r in &relays {
                    if let Ok(u) = r.parse() {
                        target = target.with_relay_url(u);
                    }
                }
                ControllerSession::connect_persisted(
                    &ep,
                    &target,
                    label,
                    PermissionMask::FULL_CONTROL,
                )
                .await?
            } else {
                bail!("请提供 --ticket <nnr1:...> 或 --peer <EndpointId>");
            };

            println!("=== 已建立认证 QUIC 会话 ===");
            println!("session_epoch      : {}", session.session_epoch);
            println!("granted_permissions: {:?}", session.granted_permissions);
            println!("paths:");
            for p in session.paths() {
                println!(
                    "  - {} selected={} direct_ip={} relay={} rtt={:.2}ms",
                    p.remote_addr, p.is_selected, p.is_direct_ip, p.is_relay, p.rtt_ms
                );
            }

            if try_input {
                let lease_id = session.acquire_input_lease(5000).await?;
                let (wire, geometry, _) = session
                    .subscribe_target(nn_core::ShareScope::Display { display_id: 0 }, None)
                    .await?;
                println!("acquired InputLease: lease_id={lease_id}");
                session
                    .send_input(
                        session.session_epoch,
                        wire,
                        geometry,
                        1,
                        InputAction::KeyDown { scancode: 0x1E },
                    )
                    .await?;
                session
                    .send_input(
                        session.session_epoch,
                        wire,
                        geometry,
                        2,
                        InputAction::KeyUp { scancode: 0x1E },
                    )
                    .await?;
                session.unsubscribe_target(wire).await?;
                println!("input round-trip   : OK");
            }

            if ping_count > 0 {
                let mut rtts_ms = Vec::with_capacity(ping_count as usize);
                for seq in 1..=ping_count {
                    let d = session.ping(seq).await?;
                    rtts_ms.push(d.as_secs_f64() * 1000.0);
                }
                rtts_ms.sort_by(|a, b| a.total_cmp(b));
                let p50 = percentile(&rtts_ms, 50.0);
                let p95 = percentile(&rtts_ms, 95.0);
                let p99 = percentile(&rtts_ms, 99.0);
                println!(
                    "ping ({ping_count} samples): p50={p50:.2}ms p95={p95:.2}ms p99={p99:.2}ms"
                );
            }

            ep.close().await;
        }
        Command::Revoke {
            data_dir,
            controller,
        } => {
            let mut trust = TrustStore::load_or_default(&data_dir)?;
            let ctrl_id: EndpointId = controller.parse().context("非法 controller EndpointId")?;
            if trust.revoke_controller(&ctrl_id) {
                trust.save(&data_dir)?;
                println!("已撤销入站控制端授权: {ctrl_id}");
            } else {
                println!("未在入站授权表中找到该控制端: {ctrl_id}");
            }
        }
        Command::SelfTest => {
            run_self_test().await?;
        }
        Command::BenchD3 {
            congestion,
            windows,
            segments,
            frames,
            frame_kb,
            pings,
            inject_reset,
        } => {
            run_bench_d3(
                congestion.into(),
                windows,
                segments,
                frames,
                frame_kb * 1024,
                pings,
                inject_reset,
            )
            .await?;
        }
        Command::BenchPerf {
            rpc_count,
            fast_count,
        } => {
            run_bench_perf(rpc_count, fast_count).await?;
        }
        Command::BenchFec { frames, frame_kb } => {
            run_bench_fec(frames, frame_kb * 1024)?;
        }
    }

    Ok(())
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = (((p / 100.0) * (sorted.len() as f64)).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[idx]
}

async fn run_self_test() -> Result<()> {
    println!("=== nnremote Phase 0 (D1 + D2) 本地端到端自检 ===");
    let host_id = DeviceIdentity::generate();
    let ctrl_id = DeviceIdentity::generate();
    let ro_id = DeviceIdentity::generate();

    let host_ep = NnEndpoint::bind(&host_id, NetworkPolicy::LoopbackOnly).await?;
    let ctrl_ep = NnEndpoint::bind(&ctrl_id, NetworkPolicy::LoopbackOnly).await?;
    let ro_ep = NnEndpoint::bind(&ro_id, NetworkPolicy::LoopbackOnly).await?;

    let state = Arc::new(Mutex::new(HostState::new(host_ep.id(), TrustStore::default())));
    let full_ticket = host_ep.issue_ticket(60, PermissionMask::FULL_CONTROL)?;
    let ro_ticket = host_ep.issue_ticket(60, PermissionMask::READ_ONLY)?;
    {
        let mut st = state.lock().await;
        st.tickets.register(full_ticket.clone());
        st.tickets.register(ro_ticket.clone());
    }

    let ep_accept = host_ep.endpoint().clone();
    let st_accept = Arc::clone(&state);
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

    // 1. 首次带外票据配对 + 路径观测 + Ping + InputLease
    let mut sess = ControllerSession::connect_with_ticket(
        &ctrl_ep,
        &full_ticket,
        "self-test-ctrl",
        PermissionMask::FULL_CONTROL,
    )
    .await?;
    let mut samples = Vec::new();
    for seq in 1..=20 {
        samples.push(sess.ping(seq).await?.as_secs_f64() * 1000.0);
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    let paths = sess.paths();
    let lease = sess.acquire_input_lease(5000).await?;
    let (wire, geometry, _) = sess
        .subscribe_target(nn_core::ShareScope::Display { display_id: 0 }, None)
        .await?;
    sess.send_input(
        sess.session_epoch,
        wire,
        geometry,
        1,
        InputAction::KeyDown { scancode: 0x1D },
    )
    .await?;
    println!(
        "[PASS] 1. 首次带外配对 + RFC9266 通道绑定 + InputLease(id={lease}) | 20x Ping p50={:.2}ms p95={:.2}ms p99={:.2}ms | paths={}",
        percentile(&samples, 50.0),
        percentile(&samples, 95.0),
        percentile(&samples, 99.0),
        paths.len()
    );

    // 2. 旧代输入必须拒绝
    let stale = sess
        .send_input(
            sess.session_epoch - 1,
            wire,
            geometry,
            2,
            InputAction::KeyDown { scancode: 0x1E },
        )
        .await;
    assert!(stale.is_err(), "旧代输入应被拒绝");
    println!("[PASS] 2. 旧代 session_epoch 输入被精准拒绝");
    drop(sess);
    tokio::time::sleep(Duration::from_millis(50)).await;

    // 3. 重放一次性票据必须被拒
    let replay = ControllerSession::connect_with_ticket(
        &ctrl_ep,
        &full_ticket,
        "replay",
        PermissionMask::FULL_CONTROL,
    )
    .await;
    assert!(replay.is_err(), "重放票据应被拒绝");
    println!("[PASS] 3. 一次性邀请票据重放被拒绝");

    // 4. 只读票据禁止输入
    let mut ro = ControllerSession::connect_with_ticket(
        &ro_ep,
        &ro_ticket,
        "ro",
        PermissionMask::FULL_CONTROL,
    )
    .await?;
    assert!(ro.acquire_input_lease(5000).await.is_err());
    println!("[PASS] 4. 只读控制端无法获取 InputLease");
    drop(ro);

    // 5. 免票据持久化重连 + 撤销立即失效
    let mut host_addr = EndpointAddr::new(host_ep.id());
    for a in host_ep.allowed_direct_addrs() {
        host_addr = host_addr.with_ip_addr(*a);
    }
    let mut reconn = ControllerSession::connect_persisted(
        &ctrl_ep,
        &host_addr,
        "self-test-ctrl",
        PermissionMask::FULL_CONTROL,
    )
    .await?;
    reconn.ping(99).await?;
    drop(reconn);
    println!("[PASS] 5. 持久化 EndpointId 免票据无人值守重连成功");

    state.lock().await.trust.revoke_controller(&ctrl_ep.id());
    let revoked = ControllerSession::connect_persisted(
        &ctrl_ep,
        &host_addr,
        "self-test-ctrl",
        PermissionMask::FULL_CONTROL,
    )
    .await;
    assert!(revoked.is_err(), "撤销后重连应被拒绝");
    println!("[PASS] 6. 撤销控制端授权后重连立即被拒绝");

    // 6. 策略隔离校验：TailnetOnly 拒绝非 tailnet 候选地址
    let ts_policy = NetworkPolicy::TailnetOnly;
    assert!(ts_policy.filter_endpoint_addr(&host_addr).is_err());
    println!("[PASS] 7. TailnetOnly 策略拒绝非 tailnet 候选地址（Fail-Closed）");

    server.abort();
    ro_ep.close().await;
    ctrl_ep.close().await;
    host_ep.close().await;
    println!("=== 全部自检通过 ===");
    Ok(())
}

async fn run_bench_d3(
    congestion: CongestionMode,
    windows: u8,
    segments: u32,
    frames: u32,
    frame_bytes: u32,
    pings: u64,
    inject_reset: bool,
) -> Result<()> {
    println!(
        "=== nnremote Phase 0 D3 基准 (congestion={congestion:?}, windows={windows}, segments={segments}, frames={frames}, frame={}KiB, inject_reset={inject_reset}) ===",
        frame_bytes / 1024
    );
    let host_id = DeviceIdentity::generate();
    let ctrl_id = DeviceIdentity::generate();

    let host_ep =
        NnEndpoint::bind_with_congestion(&host_id, NetworkPolicy::LoopbackOnly, congestion).await?;
    let ctrl_ep =
        NnEndpoint::bind_with_congestion(&ctrl_id, NetworkPolicy::LoopbackOnly, congestion).await?;

    let state = Arc::new(Mutex::new(HostState::new(
        host_ep.id(),
        TrustStore::default(),
    )));
    let ticket = host_ep.issue_ticket(60, PermissionMask::FULL_CONTROL)?;
    state.lock().await.tickets.register(ticket.clone());

    let ep_accept = host_ep.endpoint().clone();
    let st_accept = Arc::clone(&state);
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
        "bench-d3-ctrl",
        PermissionMask::FULL_CONTROL,
    )
    .await?;

    // 空载基线 Ping
    let mut idle_rtts = Vec::with_capacity(pings as usize);
    for seq in 1..=pings {
        idle_rtts.push(sess.ping(seq).await?.as_secs_f64() * 1000.0);
    }
    idle_rtts.sort_by(|a, b| a.total_cmp(b));

    // 启动多窗口并发闭合 GOP 视频分段回放
    let t0 = std::time::Instant::now();
    let planned = sess
        .start_video_bench(windows, segments, frames, frame_bytes, inject_reset)
        .await?;

    let hub = Arc::new(Mutex::new(VideoReceiverHub::default()));
    let conn_rx = sess.conn.clone();
    let hub_rx = Arc::clone(&hub);
    let rx_task = tokio::spawn(async move {
        let mut tasks = Vec::with_capacity(planned as usize);
        while tasks.len() < planned as usize {
            let mut stream = conn_rx.accept_uni().await?;
            match nn_core::proto::read_stream_kind(&mut stream).await {
                Ok(nn_core::StreamKind::VideoSegment) => {
                    let h = Arc::clone(&hub_rx);
                    tasks.push(tokio::spawn(async move {
                        receive_video_segment_body(stream, h).await
                    }));
                }
                Err(nn_core::NnError::Io(_)) => {
                    tasks.push(tokio::spawn(async move {
                        Ok(nn_core::SegmentRxSummary {
                            window_epoch: 0,
                            segment_id: 0,
                            frames_delivered: 0,
                            ended_by_reset: true,
                        })
                    }));
                }
                Ok(_) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        let mut out = Vec::with_capacity(planned as usize);
        for t in tasks {
            out.push(t.await??);
        }
        Ok::<_, anyhow::Error>(out)
    });

    // 负载下并发控制面回显 Ping
    let mut loaded_rtts = Vec::with_capacity(pings as usize);
    for seq in 1..=pings {
        loaded_rtts.push(sess.ping(10_000 + seq).await?.as_secs_f64() * 1000.0);
    }
    loaded_rtts.sort_by(|a, b| a.total_cmp(b));

    let summaries = rx_task.await??;
    let elapsed = t0.elapsed();
    let reset_count = summaries.iter().filter(|s| s.ended_by_reset).count();
    let total_delivered: u64 = summaries.iter().map(|s| s.frames_delivered).sum();
    let approx_mb = (total_delivered as f64) * (frame_bytes as f64) / (1024.0 * 1024.0);
    let mbps = (approx_mb * 8.0) / elapsed.as_secs_f64().max(0.001);

    println!(
        "空载回显 ({pings}x)  : p50={:.2}ms  p95={:.2}ms  p99={:.2}ms",
        percentile(&idle_rtts, 50.0),
        percentile(&idle_rtts, 95.0),
        percentile(&idle_rtts, 99.0)
    );
    println!(
        "并发负载回显 ({pings}x): p50={:.2}ms  p95={:.2}ms  p99={:.2}ms  (p95 增量: {:+.2}ms)",
        percentile(&loaded_rtts, 50.0),
        percentile(&loaded_rtts, 95.0),
        percentile(&loaded_rtts, 99.0),
        percentile(&loaded_rtts, 95.0) - percentile(&idle_rtts, 95.0)
    );
    println!(
        "视频分段接收       : segments={}/{}, delivered_frames={}, reset_segments={}, elapsed={:.1}ms, throughput≈{:.1} Mbps",
        summaries.len(),
        planned,
        total_delivered,
        reset_count,
        elapsed.as_secs_f64() * 1000.0,
        mbps
    );

    let guard = hub.lock().await;
    for w in 1..=(windows as u64) {
        if let Some(st) = guard.stats(w) {
            println!(
                "  window#{w}: delivered={}, rejected_stale={}, rejected_orphan_p={}",
                st.delivered_frames, st.rejected_stale_segment_frames, st.rejected_orphan_p_frames
            );
            assert_eq!(st.rejected_orphan_p_frames, 0, "严禁交付任何孤立 P 帧！");
        }
    }

    drop(guard);
    drop(sess);
    server.abort();
    ctrl_ep.close().await;
    host_ep.close().await;
    println!("=== D3 基准验证通过 ===");
    Ok(())
}

async fn run_bench_perf(rpc_count: u64, fast_count: u64) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    struct CounterHooks {
        received: AtomicU64,
    }
    impl HostHooks for CounterHooks {
        fn on_input(&self, _w: u64, _g: u64, _action: &InputAction) {
            self.received.fetch_add(1, Ordering::Relaxed);
        }
    }

    println!("=== nnremote 极速通道前后对比实测 (bench-perf) ===");
    let host_id = DeviceIdentity::generate();
    let ctrl_id = DeviceIdentity::generate();
    let host_ep = NnEndpoint::bind(&host_id, NetworkPolicy::LoopbackOnly).await?;
    let ctrl_ep = NnEndpoint::bind(&ctrl_id, NetworkPolicy::LoopbackOnly).await?;

    let hooks = Arc::new(CounterHooks {
        received: AtomicU64::new(0),
    });
    let mut hs = HostState::new(host_ep.id(), TrustStore::default());
    hs.hooks = Some(hooks.clone());
    let ticket = host_ep.issue_ticket(60, PermissionMask::FULL_CONTROL)?;
    hs.tickets.register(ticket.clone());
    let host_state = Arc::new(Mutex::new(hs));

    let ep_accept = host_ep.endpoint().clone();
    let st_accept = Arc::clone(&host_state);
    let server = tokio::spawn(async move {
        while let Some(inc) = ep_accept.accept().await {
            let st = Arc::clone(&st_accept);
            tokio::spawn(async move {
                if let Ok(conn) = inc.await {
                    let _ = handle_host_connection(conn, st).await;
                }
            });
        }
    });

    // 1. 流水线单 RTT 建连耗时
    let t_conn = Instant::now();
    let mut sess = ControllerSession::connect_with_ticket(
        &ctrl_ep,
        &ticket,
        "bench-perf-ctrl",
        PermissionMask::FULL_CONTROL,
    )
    .await?;
    let connect_ms = t_conn.elapsed().as_secs_f64() * 1000.0;
    sess.acquire_input_lease(30_000).await?;
    let (wire, geometry, _) = sess
        .subscribe_target(nn_core::ShareScope::Display { display_id: 0 }, None)
        .await?;

    // 2. 旧路径：JSON RPC + 等待 InputAck
    let t_rpc = Instant::now();
    for seq in 1..=rpc_count {
        sess.send_input(
            sess.session_epoch,
            wire,
            geometry,
            seq,
            InputAction::MouseMove {
                norm_x: 0.5,
                norm_y: 0.5,
            },
        )
        .await?;
    }
    let rpc_elapsed = t_rpc.elapsed();
    let rpc_ops = (rpc_count as f64) / rpc_elapsed.as_secs_f64();
    let rpc_us_per_call = (rpc_elapsed.as_secs_f64() * 1_000_000.0) / (rpc_count as f64);

    // 3. 新路径 A：QUIC Datagram 鼠标移动（无锁、零 JSON、零 ACK 阻塞）
    let fast = sess.create_fast_input_sender();
    hooks.received.store(0, Ordering::Relaxed);
    let t_dg = Instant::now();
    for seq in 1..=fast_count {
        fast.send_fast(
            wire,
            geometry,
            seq,
            InputAction::MouseMove {
                norm_x: (seq as f32) / (fast_count as f32),
                norm_y: 0.5,
            },
        );
    }
    let dg_elapsed = t_dg.elapsed();
    let dg_ops = (fast_count as f64) / dg_elapsed.as_secs_f64();
    let dg_us_per_call = (dg_elapsed.as_secs_f64() * 1_000_000.0) / (fast_count as f64);

    // 4. 新路径 B：独立高优先级二进制 StreamKind::Input（可靠有序键盘事件）
    let t_bin = Instant::now();
    for seq in (fast_count + 1)..=(fast_count * 2) {
        fast.send_fast(wire, geometry, seq, InputAction::KeyDown { scancode: 0x04 });
    }
    let bin_elapsed = t_bin.elapsed();
    let bin_ops = (fast_count as f64) / bin_elapsed.as_secs_f64();
    let bin_us_per_call = (bin_elapsed.as_secs_f64() * 1_000_000.0) / (fast_count as f64);

    tokio::time::sleep(Duration::from_millis(60)).await;
    let host_delivered = hooks.received.load(Ordering::Relaxed);

    // 仅量度有界队列的入队和出队，不含网络 I/O。
    let mut queue = nn_core::SubscriberVideoQueue::new(512 * 1024, 4);
    let sample_au = Arc::new(EncodedAccessUnit {
        window_epoch: 1,
        geometry_epoch: 1,
        codec_config_gen: 1,
        segment_id: 1,
        frame_seq: 1,
        pts_us: 16_666,
        codec: VideoCodec::H264_8Bit,
        kind: FrameKind::Predicted,
        coded_width: 1920,
        coded_height: 1088,
        visible_width: 1920,
        visible_height: 1080,
        payload: bytes::Bytes::from(vec![0xAAu8; 32 * 1024]),
    });
    queue.push(
        Arc::new(EncodedAccessUnit {
            kind: FrameKind::IdrWithConfig,
            ..(*sample_au).clone()
        }),
        Instant::now(),
    );
    queue.pop_next();
    let t_vid = Instant::now();
    for _ in 0..10_000u32 {
        queue.push(Arc::clone(&sample_au), Instant::now());
        std::hint::black_box(queue.pop_next());
    }
    let vid_elapsed = t_vid.elapsed();
    let vid_fps = 10_000.0 / vid_elapsed.as_secs_f64();

    println!("1. 流水线单 RTT 首次建连认证耗时  : {connect_ms:.2} ms");
    println!(
        "2. 旧路径 (JSON RPC + 等 ACK)     : {:.0} ops/s | 单次调用阻塞 {:.1} µs",
        rpc_ops, rpc_us_per_call
    );
    println!(
        "3. 新路径 A (QUIC Datagram 鼠标)  : {:.0} ops/s | 单次调用阻塞 {:.2} µs | 加速比 {:.1}x",
        dg_ops,
        dg_us_per_call,
        dg_ops / rpc_ops
    );
    println!(
        "4. 新路径 B (二进制可靠输入流)    : {:.0} ops/s | 单次调用阻塞 {:.2} µs | 加速比 {:.1}x (Host 实收 {host_delivered})",
        bin_ops,
        bin_us_per_call,
        bin_ops / rpc_ops
    );
    println!(
        "5. 单订阅视频队列 (本地模拟)       : {:.0} frames/s (单帧入队和出队 {:.2} µs)",
        vid_fps,
        (vid_elapsed.as_secs_f64() * 1_000_000.0) / 10_000.0
    );

    drop(fast);
    drop(sess);
    server.abort();
    ctrl_ep.close().await;
    host_ep.close().await;
    Ok(())
}

fn next_xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn run_bench_fec(frames: u32, frame_bytes: usize) -> Result<()> {
    use std::time::Instant;

    let frames = frames.clamp(20, 2000);
    let frame_bytes = frame_bytes.clamp(4 * 1024, 128 * 1024);
    println!("=== nnremote 弱网 GF(256) RS-FEC + Trendline ABR 实测基准 ===");
    println!(
        "测试配置: {} 帧 × {} KiB/帧 (MTU 分片={} B)",
        frames,
        frame_bytes / 1024,
        DEFAULT_FEC_SHARD_BYTES
    );

    let payload: Vec<u8> = (0..frame_bytes)
        .map(|i| ((i.wrapping_mul(131) ^ (i >> 3)) & 0xFF) as u8)
        .collect();
    let total_mb = (frames as f64 * frame_bytes as f64) / (1024.0 * 1024.0);

    // 1. 编码吞吐（20% 冗余）
    let t_enc = Instant::now();
    let mut sample_k = 0usize;
    let mut sample_m = 0usize;
    let mut sample_shards = Vec::new();
    for _ in 0..frames {
        let (k, m, _sl, shards) = fec_encode_block(&payload, DEFAULT_FEC_SHARD_BYTES, 20)?;
        sample_k = k;
        sample_m = m;
        sample_shards = shards;
    }
    let enc_elapsed = t_enc.elapsed();
    let enc_us = (enc_elapsed.as_secs_f64() * 1_000_000.0) / (frames as f64);
    let enc_mbps = total_mb / enc_elapsed.as_secs_f64();

    // 2. 无丢包系统码快速拼装路径（零 GF(256) 求逆）
    let full_rx: Vec<Option<Vec<u8>>> = sample_shards.iter().cloned().map(Some).collect();
    let t_fast = Instant::now();
    for _ in 0..frames {
        let out = fec_decode_block(sample_k, sample_m, payload.len(), &full_rx)?;
        debug_assert_eq!(out.len(), payload.len());
    }
    let fast_elapsed = t_fast.elapsed();
    let fast_us = (fast_elapsed.as_secs_f64() * 1_000_000.0) / (frames as f64);
    let fast_mbps = total_mb / fast_elapsed.as_secs_f64();

    // 3. 连续突发丢失 sample_m 个相邻数据分片 -> GF(256) 高斯-约当 0-RTT 原地数学还原
    let mut burst_rx = full_rx;
    for slot in burst_rx.iter_mut().skip(2).take(sample_m) {
        *slot = None;
    }
    let t_rec = Instant::now();
    for _ in 0..frames {
        let out = fec_decode_block(sample_k, sample_m, payload.len(), &burst_rx)?;
        assert_eq!(out, payload);
    }
    let rec_elapsed = t_rec.elapsed();
    let rec_us = (rec_elapsed.as_secs_f64() * 1_000_000.0) / (frames as f64);
    let rec_mbps = total_mb / rec_elapsed.as_secs_f64();

    println!(
        "1. FEC 编码 (k={sample_k}, m={sample_m}, 20% 冗余)      : {enc_us:.1} µs/帧 | {enc_mbps:.1} MB/s"
    );
    println!(
        "2. 0% 丢包快速拼装 (零 GF 计算)         : {fast_us:.1} µs/帧 | {fast_mbps:.1} MB/s"
    );
    println!(
        "3. 连续突发丢 {sample_m} 包 0-RTT GF(256) 还原   : {rec_us:.1} µs/帧 | {rec_mbps:.1} MB/s (100% 字节精确一致)"
    );

    // 4. 不同弱网丢包场景下：无 FEC 整帧直达率 vs 开启 RS-FEC 0-RTT 整帧恢复率
    println!("\n--- 模拟弱网丢包 0-RTT 整帧直达率对比（每场景 {frames} 帧） ---");
    let scenarios: &[(&str, u8, f64, usize)] = &[
        ("5% 随机丢包  (FEC=15%)", 15, 0.05, 0),
        ("10% 随机丢包 (FEC=25%)", 25, 0.10, 0),
        ("突发连续丢 4 包 (FEC=20%)", 20, 0.0, 4),
    ];
    let base_au = EncodedAccessUnit {
        window_epoch: 1,
        geometry_epoch: 1,
        codec_config_gen: 1,
        segment_id: 1,
        frame_seq: 1,
        pts_us: 16_666,
        codec: VideoCodec::H264_8Bit,
        kind: FrameKind::Predicted,
        coded_width: 1920,
        coded_height: 1088,
        visible_width: 1920,
        visible_height: 1080,
        payload: bytes::Bytes::from(payload),
    };

    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    for &(label, fec_pct, rand_loss, burst_drop) in scenarios {
        let mut rx = FecFrameReassembler::new(16);
        let mut no_fec_intact = 0u32;
        let mut fec_recovered = 0u32;
        for seq in 1..=(frames as u64) {
            let mut au = base_au.clone();
            au.frame_seq = seq;
            let dgrams = encode_au_to_fec_datagrams(&au, fec_pct)?;
            let k = dgrams.first().map(|d| d[58] as usize).unwrap_or(1);
            let burst_start = if burst_drop > 0 {
                (next_xorshift64(&mut rng) as usize) % k.max(1)
            } else {
                usize::MAX
            };
            let mut all_data_ok = true;
            let mut frame_ok = false;
            for (idx, pkt) in dgrams.iter().enumerate() {
                let dropped = if burst_drop > 0 {
                    idx >= burst_start && idx < burst_start + burst_drop
                } else {
                    ((next_xorshift64(&mut rng) % 10_000) as f64) < rand_loss * 10_000.0
                };
                if dropped {
                    if idx < k {
                        all_data_ok = false;
                    }
                    continue;
                }
                if rx.push_datagram_au(pkt)?.is_some() {
                    frame_ok = true;
                }
            }
            if all_data_ok {
                no_fec_intact += 1;
            }
            if frame_ok {
                fec_recovered += 1;
            }
        }
        let raw_pct = (no_fec_intact as f64 * 100.0) / (frames as f64);
        let fec_ok_pct = (fec_recovered as f64 * 100.0) / (frames as f64);
        println!(
            "  {label:<26} | 无 FEC 0-RTT 直达: {raw_pct:5.1}% -> 开启 FEC 0-RTT 恢复: {fec_ok_pct:5.1}% (纠错还原 {} 帧)",
            rx.recovered_with_parity
        );
    }

    // 5. Trendline ABR + BBR3 拥塞阶跃与自愈轨迹
    println!("\n--- Trendline ABR + BBR3 实时调码率与 FEC 联动轨迹 ---");
    let mut abr = AbrController::new(12_000_000, 1_500_000, 25_000_000);
    let mut t = Instant::now();
    let trace: &[(&str, AbrObservation)] = &[
        (
            "T+0.0s 局域网基线",
            AbrObservation {
                rtt_ms: 1.8,
                congestion_events: 0,
                loss_ratio: 0.0,
                is_relay: false,
                bbr_bandwidth_bps: Some(80_000_000),
            },
        ),
        (
            "T+0.3s 弱网排队抖动",
            AbrObservation {
                rtt_ms: 42.0,
                congestion_events: 0,
                loss_ratio: 0.01,
                is_relay: false,
                bbr_bandwidth_bps: Some(15_000_000),
            },
        ),
        (
            "T+0.6s 5%丢包+拥塞",
            AbrObservation {
                rtt_ms: 68.0,
                congestion_events: 2,
                loss_ratio: 0.05,
                is_relay: false,
                bbr_bandwidth_bps: Some(7_000_000),
            },
        ),
        (
            "T+0.9s 持续重度弱网",
            AbrObservation {
                rtt_ms: 85.0,
                congestion_events: 1,
                loss_ratio: 0.11,
                is_relay: true,
                bbr_bandwidth_bps: Some(4_500_000),
            },
        ),
        (
            "T+3.5s 恢复直连健康",
            AbrObservation {
                rtt_ms: 2.0,
                congestion_events: 0,
                loss_ratio: 0.0,
                is_relay: false,
                bbr_bandwidth_bps: Some(60_000_000),
            },
        ),
    ];
    for (idx, (stage, obs)) in trace.iter().enumerate() {
        let reps = if idx == trace.len() - 1 { 10 } else { 1 };
        let mut last = abr.observe(*obs, t);
        for _ in 1..reps {
            t += Duration::from_millis(250);
            last = abr.observe(*obs, t);
        }
        t += Duration::from_millis(250);
        println!(
            "  {stage:<18} -> 目标码率 {:5.2} Mbps | FEC 冗余 {:2}% | 原因 {:?}",
            last.target_bitrate_bps as f64 / 1_000_000.0,
            last.fec_redundancy_pct,
            last.reason
        );
    }

    Ok(())
}
