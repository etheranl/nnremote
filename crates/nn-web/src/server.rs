//! `nn-web` HTTP 信令与嵌入式响应式 Web Viewer 服务：
//! - 默认绑定 `127.0.0.1:8420`（或由用户显式绑定至 Tailscale/LAN 网卡），将前端与信令置于同一可信域；
//! - 复用 `nn-core` 的三档网络隔离策略、方向性零信任、RFC 9266 票据配对与免票据持久化重连；
//! - 向浏览器提供标准 WebRTC H.264 视频轨与 `nn-control` DataChannel。

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use iroh::EndpointAddr;
use nn_core::media::{read_video_frame, read_video_segment_header, EncodedAccessUnit, VideoReceiverHub};
use nn_core::proto::{read_control_msg, read_stream_kind, ControlMsg, StreamKind};
use nn_core::{
    run_fec_datagram_receiver, ControllerSession, DeviceIdentity, DisplayModesInfo,
    DisplayScaleInfo, KnownHostRecord, NetworkPolicy, NnEndpoint, PairingTicket, PermissionMask,
    StreamPreferences, TrustStore, WindowNode,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, Mutex};
use tokio::task::JoinHandle;

use crate::webrtc::{cursor_shape_name, start_webrtc_peer, GatewayToBrowserMsg, WebRtcPeerHandle};

const INDEX_HTML: &str = include_str!("../web/index.html");
const MANIFEST_JSON: &str = include_str!("../web/manifest.webmanifest");
const LOGO_SVG: &str = include_str!("../../../assets/logo/nnremote-logo.svg");
const WORDMARK_SVG: &str = include_str!("../../../assets/logo/nnremote-brand-text.svg");
const ICON_192_PNG: &[u8] = include_bytes!("../../../assets/logo/nnremote-icon-192.png");

struct ActiveGatewaySession {
    endpoint: NnEndpoint,
    session: Arc<Mutex<ControllerSession>>,
    session_epoch: u64,
    rx_task: JoinHandle<()>,
    telemetry_task: JoinHandle<()>,
    video_tx: broadcast::Sender<Arc<EncodedAccessUnit>>,
    push_tx: broadcast::Sender<GatewayToBrowserMsg>,
    webrtc_peer: Option<WebRtcPeerHandle>,
}

pub struct GatewayState {
    data_dir: PathBuf,
    bind_ip: IpAddr,
    active: Mutex<Option<ActiveGatewaySession>>,
}

#[derive(Serialize)]
struct StatusResponse {
    connected: bool,
    known_hosts: Vec<KnownHostRecord>,
}

#[derive(Deserialize)]
struct ConnectRequest {
    policy: String,
    relay_url: Option<String>,
    ticket: Option<String>,
    host_id: Option<String>,
    #[serde(default)]
    resolution_mode: Option<String>,
    #[serde(default)]
    client_width: Option<u32>,
    #[serde(default)]
    client_height: Option<u32>,
    #[serde(default)]
    restore_on_disconnect: Option<bool>,
    #[serde(default)]
    max_fps: Option<u32>,
    #[serde(default)]
    max_bitrate_mbps: Option<u32>,
    #[serde(default)]
    show_remote_cursor: Option<bool>,
}

#[derive(Serialize)]
struct ConnectResponse {
    session_epoch: u64,
    path_badge: String,
    windows: Vec<WindowNode>,
    display_scale: DisplayScaleInfo,
    display_modes: DisplayModesInfo,
}

#[derive(Deserialize)]
struct OfferRequest {
    sdp: String,
}

#[derive(Serialize)]
struct OfferResponse {
    sdp: String,
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

fn parse_policy(name: &str, relay_url: Option<String>) -> NetworkPolicy {
    match name {
        "public-p2p" => NetworkPolicy::PublicP2P,
        "tailnet-only" => NetworkPolicy::TailnetOnly,
        "loopback" => NetworkPolicy::LoopbackOnly,
        "wan" => {
            let relays = relay_url
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .into_iter()
                .collect();
            NetworkPolicy::AllowSelfHostedWan { relay_urls: relays }
        }
        _ => NetworkPolicy::LanAndTailnet,
    }
}

fn format_path_badge(paths: &[nn_core::PathSnapshot]) -> String {
    if let Some(sel) = paths.iter().find(|p| p.is_selected).or_else(|| paths.first()) {
        let kind = if sel.is_relay { "Relay 中继" } else { "直连 P2P" };
        format!("{kind} · {:.1} ms · {}", sel.rtt_ms, sel.remote_addr)
    } else {
        "已连接".into()
    }
}

pub fn build_router(data_dir: PathBuf, bind_ip: IpAddr) -> Router {
    let state = Arc::new(GatewayState {
        data_dir,
        bind_ip,
        active: Mutex::new(None),
    });

    Router::new()
        .route("/", get(serve_index))
        .route("/favicon.svg", get(serve_logo_svg))
        .route("/wordmark.svg", get(serve_wordmark_svg))
        .route("/icon-192.png", get(serve_icon_png))
        .route("/manifest.webmanifest", get(serve_manifest))
        .route("/api/status", get(api_status))
        .route("/api/connect", post(api_connect))
        .route("/api/webrtc/offer", post(api_webrtc_offer))
        .route("/api/disconnect", post(api_disconnect))
        .with_state(state)
}

async fn serve_index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn serve_logo_svg() -> Response {
    ([(header::CONTENT_TYPE, "image/svg+xml")], LOGO_SVG).into_response()
}

async fn serve_wordmark_svg() -> Response {
    ([(header::CONTENT_TYPE, "image/svg+xml")], WORDMARK_SVG).into_response()
}

async fn serve_icon_png() -> Response {
    ([(header::CONTENT_TYPE, "image/png")], ICON_192_PNG).into_response()
}

async fn serve_manifest() -> Response {
    (
        [(header::CONTENT_TYPE, "application/manifest+json")],
        MANIFEST_JSON,
    )
        .into_response()
}

async fn api_status(State(st): State<Arc<GatewayState>>) -> Json<StatusResponse> {
    let connected = st.active.lock().await.is_some();
    let known_hosts = TrustStore::load_or_default(&st.data_dir)
        .map(|s| s.known_hosts().cloned().collect())
        .unwrap_or_default();
    Json(StatusResponse {
        connected,
        known_hosts,
    })
}

async fn teardown_active(st: &GatewayState) {
    if let Some(mut old) = st.active.lock().await.take() {
        if let Some(peer) = old.webrtc_peer.take() {
            peer.abort();
        }
        old.telemetry_task.abort();
        old.rx_task.abort();
        old.endpoint.close().await;
    }
}

async fn api_connect(
    State(st): State<Arc<GatewayState>>,
    Json(req): Json<ConnectRequest>,
) -> Result<Json<ConnectResponse>, (StatusCode, Json<ErrorBody>)> {
    teardown_active(&st).await;

    let policy = parse_policy(&req.policy, req.relay_url);
    let identity = DeviceIdentity::load_or_create(&st.data_dir).map_err(err_500)?;
    let endpoint = NnEndpoint::bind(&identity, policy).await.map_err(err_400)?;

    let session_res = if let Some(ticket_str) = req.ticket.as_deref().filter(|s| !s.trim().is_empty()) {
        let ticket = PairingTicket::decode(ticket_str.trim()).map_err(err_400)?;
        let s = ControllerSession::connect_with_ticket(
            &endpoint,
            &ticket,
            "NNRemote-Web-Viewer",
            PermissionMask::FULL_CONTROL,
        )
        .await;
        if s.is_ok() {
            if let Ok(host_id) = ticket.host_endpoint_id() {
                let mut store = TrustStore::load_or_default(&st.data_dir).unwrap_or_default();
                let label = format!("Host-{}", &ticket.host_id[..ticket.host_id.len().min(8)]);
                store.upsert_known_host(
                    host_id,
                    label,
                    ticket.direct_addrs.clone(),
                    ticket.relay_urls.clone(),
                );
                let _ = store.save(&st.data_dir);
            }
        }
        s
    } else if let Some(host_id_str) = req.host_id.as_deref().filter(|s| !s.trim().is_empty()) {
        let host_id = host_id_str
            .trim()
            .parse()
            .map_err(|_| err_400("无效的 Host EndpointId"))?;
        let store = TrustStore::load_or_default(&st.data_dir).unwrap_or_default();
        let rec = store
            .get_known_host(&host_id)
            .cloned()
            .ok_or_else(|| err_400("未找到已配对主机记录"))?;
        let mut target = EndpointAddr::new(host_id);
        for sock in &rec.direct_addrs {
            target = target.with_ip_addr(*sock);
        }
        for url in &rec.relay_urls {
            if let Ok(parsed) = url.parse() {
                target = target.with_relay_url(parsed);
            }
        }
        ControllerSession::connect_persisted(
            &endpoint,
            &target,
            "NNRemote-Web-Viewer",
            PermissionMask::FULL_CONTROL,
        )
        .await
    } else {
        endpoint.close().await;
        return Err(err_400("请提供一次性配对票据或选择已配对主机"));
    };

    let mut session = match session_res {
        Ok(s) => s,
        Err(e) => {
            endpoint.close().await;
            return Err(err_400(e));
        }
    };

    let session_epoch = session.session_epoch;
    let _ = session.acquire_input_lease(30_000).await;
    let max_fps = req.max_fps.unwrap_or(60);
    let _ = session
        .set_stream_preferences(StreamPreferences {
            max_fps,
            max_bitrate_mbps: req.max_bitrate_mbps.unwrap_or(0),
            show_remote_cursor: req.show_remote_cursor.unwrap_or(false),
        })
        .await;
    let mut display_modes = session.get_display_modes(0).await.unwrap_or_default();
    if display_modes.supported {
        let restore = req.restore_on_disconnect.unwrap_or(true);
        let target_wh = match req.resolution_mode.as_deref() {
            Some("match_client") => match (req.client_width, req.client_height) {
                (Some(w), Some(h)) if w >= 800 && h >= 600 => Some((w, h)),
                _ => None,
            },
            Some("1920x1080") => Some((1920, 1080)),
            Some("2560x1440") => Some((2560, 1440)),
            Some("3840x2160") => Some((3840, 2160)),
            _ => None,
        };
        if let Some((tw, th)) = target_wh {
            if let Ok(updated) = session
                .set_display_mode(0, tw, th, max_fps, restore)
                .await
            {
                display_modes = updated;
            }
        }
    }
    let windows = session.list_windows().await.unwrap_or_default();
    let display_scale = session.get_display_scale(0).await.unwrap_or_default();
    let path_badge = format_path_badge(&session.paths());

    let conn = session.conn.clone();
    let session_arc = Arc::new(Mutex::new(session));
    let (video_tx, _) = broadcast::channel(64);
    let (push_tx, _) = broadcast::channel(64);

    let rx_vtx = video_tx.clone();
    let rx_ptx = push_tx.clone();
    let rx_task = tokio::spawn(async move {
        let hub = Arc::new(Mutex::new(VideoReceiverHub::default()));
        let conn_uni = conn.clone();
        let hub_uni = Arc::clone(&hub);
        let vtx_uni = rx_vtx.clone();
        let uni_loop = async move {
            while let Ok(mut uni) = conn_uni.accept_uni().await {
                let h = Arc::clone(&hub_uni);
                let vtx = vtx_uni.clone();
                let ptx = rx_ptx.clone();
                tokio::spawn(async move {
                    let Ok(kind) = read_stream_kind(&mut uni).await else {
                        return;
                    };
                    match kind {
                        StreamKind::VideoSegment => {
                            let Ok(seg_hdr) = read_video_segment_header(&mut uni).await else {
                                return;
                            };
                            while let Ok(Some(au)) = read_video_frame(&mut uni, &seg_hdr).await {
                                if h.lock().await.accept_for_decode(&au) {
                                    let _ = vtx.send(Arc::new(au));
                                }
                            }
                        }
                        StreamKind::Control => {
                            while let Ok(msg) = read_control_msg(&mut uni).await {
                                match msg {
                                    ControlMsg::ClipboardInline { text_utf8, .. } => {
                                        let _ = ptx.send(GatewayToBrowserMsg::ClipboardText {
                                            text: text_utf8,
                                        });
                                    }
                                    ControlMsg::CursorShape(upd) => {
                                        let _ = ptx.send(GatewayToBrowserMsg::CursorShape {
                                            shape: cursor_shape_name(&upd.shape),
                                            visible: upd.visible,
                                            captured_in_video: upd.captured_in_video,
                                        });
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                });
            }
        };

        let fec_loop = run_fec_datagram_receiver(conn, hub, move |au| {
            let _ = rx_vtx.send(Arc::new(au));
        });

        tokio::select! {
            _ = uni_loop => {}
            _ = fec_loop => {}
        }
    });

    let tel_sess = Arc::clone(&session_arc);
    let tel_ptx = push_tx.clone();
    let telemetry_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(2));
        loop {
            ticker.tick().await;
            let mut guard = tel_sess.lock().await;
            let badge = format_path_badge(&guard.paths());
            let _ = guard.acquire_input_lease(30_000).await;
            drop(guard);
            let _ = tel_ptx.send(GatewayToBrowserMsg::PathTelemetry { badge });
        }
    });

    *st.active.lock().await = Some(ActiveGatewaySession {
        endpoint,
        session: session_arc,
        session_epoch,
        rx_task,
        telemetry_task,
        video_tx,
        push_tx,
        webrtc_peer: None,
    });

    Ok(Json(ConnectResponse {
        session_epoch,
        path_badge,
        windows,
        display_scale,
        display_modes,
    }))
}

async fn api_webrtc_offer(
    State(st): State<Arc<GatewayState>>,
    Json(req): Json<OfferRequest>,
) -> Result<Json<OfferResponse>, (StatusCode, Json<ErrorBody>)> {
    let mut guard = st.active.lock().await;
    let active = guard
        .as_mut()
        .ok_or_else(|| err_400("尚未建立 Host QUIC 连接，请先调用 /api/connect"))?;

    if let Some(old_peer) = active.webrtc_peer.take() {
        old_peer.abort();
    }

    let (answer_sdp, peer_handle) = start_webrtc_peer(
        &req.sdp,
        st.bind_ip,
        Arc::clone(&active.session),
        active.session_epoch,
        active.video_tx.subscribe(),
        active.push_tx.subscribe(),
    )
    .await
    .map_err(err_400)?;

    active.webrtc_peer = Some(peer_handle);
    Ok(Json(OfferResponse { sdp: answer_sdp }))
}

async fn api_disconnect(State(st): State<Arc<GatewayState>>) -> StatusCode {
    teardown_active(&st).await;
    StatusCode::NO_CONTENT
}

fn err_400(e: impl ToString) -> (StatusCode, Json<ErrorBody>) {
    (
        StatusCode::BAD_REQUEST,
        Json(ErrorBody {
            error: e.to_string(),
        }),
    )
}

fn err_500(e: impl ToString) -> (StatusCode, Json<ErrorBody>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ErrorBody {
            error: e.to_string(),
        }),
    )
}

pub async fn serve(bind_addr: SocketAddr, data_dir: PathBuf) -> anyhow::Result<()> {
    let app = build_router(data_dir, bind_addr.ip());
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    tracing::info!(%bind_addr, "NNRemote Web Viewer 网关已启动 -> http://{bind_addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nn_core::{handle_host_connection, HostState};
    use str0m::media::{Direction, MediaKind};
    use str0m::Rtc;
    use std::time::Instant;

    #[tokio::test]
    async fn web_gateway_connects_host_and_negotiates_h264_webrtc_sdp() {
        // 1. 启动本地 Loopback Host
        let host_id = DeviceIdentity::generate();
        let host_ep = NnEndpoint::bind(&host_id, NetworkPolicy::LoopbackOnly)
            .await
            .unwrap();
        let host_state = Arc::new(Mutex::new(HostState::new(
            host_ep.id(),
            TrustStore::default(),
        )));
        let ticket = host_ep
            .issue_ticket(60, PermissionMask::FULL_CONTROL)
            .unwrap();
        let ticket_str = ticket.encode().unwrap();
        host_state.lock().await.tickets.register(ticket);

        let ep_accept = host_ep.endpoint().clone();
        let st_accept = Arc::clone(&host_state);
        let host_task = tokio::spawn(async move {
            while let Some(inc) = ep_accept.accept().await {
                let st = Arc::clone(&st_accept);
                tokio::spawn(async move {
                    if let Ok(conn) = inc.await {
                        let _ = handle_host_connection(conn, st).await;
                    }
                });
            }
        });

        // 2. 启动 Gateway HTTP 服务在随机 loopback 端口
        let tmp = std::env::temp_dir().join(format!("nn-web-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(tmp.clone(), addr.ip());
        let srv_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // 3. 模拟浏览器调用 POST /api/connect + POST /api/webrtc/offer (真实 str0m H.264 Offer/Answer!)
        let mut client_rtc = Rtc::builder()
            .clear_codecs()
            .enable_h264(true)
            .build(Instant::now());
        client_rtc.add_local_candidate(
            str0m::Candidate::host("127.0.0.1:50000".parse().unwrap(), "udp").unwrap(),
        );
        let mut sdp = client_rtc.sdp_api();
        let _mid = sdp.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        let _cid = sdp.add_channel("nn-control".into());
        let (offer, _pending) = sdp.apply().unwrap();
        let offer_str = offer.to_sdp_string();

        // 直接通过 Axum Service 调用或原生 TCP，避免额外测试 HTTP 依赖
        let connect_json = serde_json::json!({
            "policy": "loopback",
            "ticket": ticket_str,
        })
        .to_string();

        let resp_connect = raw_http_post(addr, "/api/connect", &connect_json).await;
        assert!(resp_connect.starts_with("HTTP/1.1 200"), "resp={resp_connect}");

        let offer_json = serde_json::json!({ "sdp": offer_str }).to_string();
        let resp_offer = raw_http_post(addr, "/api/webrtc/offer", &offer_json).await;
        assert!(resp_offer.starts_with("HTTP/1.1 200"), "resp={resp_offer}");
        assert!(resp_offer.contains("H264"), "answer 应包含 H264 协商结果");
        assert!(resp_offer.contains("webrtc-datachannel"), "answer 应包含 DataChannel");

        let resp_disc = raw_http_post(addr, "/api/disconnect", "{}").await;
        assert!(resp_disc.starts_with("HTTP/1.1 204"));

        srv_task.abort();
        host_task.abort();
        host_ep.close().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    async fn raw_http_post(addr: SocketAddr, path: &str, body: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        stream.read_to_end(&mut out).await.unwrap();
        String::from_utf8_lossy(&out).to_string()
    }
}
