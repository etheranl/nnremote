//! 基于纯 Rust `str0m 0.26` 的薄 WebRTC 网关会话：
//! - 严格采用浏览器原生标准 **WebRTC H.264 Video Track**（`<video autoplay playsinline>` 硬件解码，跨桌面与 iOS/Android 浏览器通用）；
//! - 遵循 str0m 单变更不变量（每次 mutate 后立即 drain `poll_output` 至 `Output::Timeout`）；
//! - 浏览器发出的 PLI/FIR `KeyframeRequest` 自动透传至 `ControllerSession::request_keyframe`；
//! - `nn-control` DataChannel 双向透传窗口枚举/订阅、键鼠与 IME 输入（经 `nn_core::keymap::dom_code_to_hid` 统一转为 USB HID）、剪贴板与光标形状。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nn_core::media::{EncodedAccessUnit, VideoCodec};
use nn_core::proto::InputAction;
use nn_core::{
    keymap, ControllerSession, DisplayModesInfo, DisplayScaleInfo, FastInputSender, ShareScope,
    StreamPreferences, SystemCursorShape, WindowNode,
};
use serde::{Deserialize, Serialize};
use str0m::channel::ChannelId;
use str0m::change::SdpOffer;
use str0m::format::Codec;
use str0m::media::{MediaKind, MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{broadcast, mpsc, Mutex};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

/// 网关发向浏览器 DataChannel 的下行消息。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GatewayToBrowserMsg {
    Windows {
        windows: Vec<WindowNode>,
    },
    Subscribed {
        window_epoch: u64,
        geometry_epoch: u64,
    },
    PathTelemetry {
        badge: String,
    },
    ClipboardText {
        text: String,
    },
    CursorShape {
        shape: String,
        visible: bool,
        captured_in_video: bool,
    },
    DisplayScale {
        info: DisplayScaleInfo,
    },
    DisplayModes {
        info: DisplayModesInfo,
    },
    Error {
        message: String,
    },
}

/// 浏览器通过 DataChannel 发向网关的上行控制与输入消息。
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrowserToGatewayMsg {
    ListWindows,
    Subscribe {
        scope: String,
        target_id: u64,
    },
    Unsubscribe {
        window_epoch: u64,
    },
    RequestKeyframe,
    MouseMove {
        norm_x: f32,
        norm_y: f32,
    },
    MouseDown {
        button: u8,
        norm_x: f32,
        norm_y: f32,
    },
    MouseUp {
        button: u8,
        norm_x: f32,
        norm_y: f32,
    },
    Scroll {
        delta_x: f32,
        delta_y: f32,
        norm_x: f32,
        norm_y: f32,
    },
    KeyDown {
        code: String,
    },
    KeyUp {
        code: String,
    },
    HidDown {
        hid: u32,
    },
    HidUp {
        hid: u32,
    },
    ImeCommit {
        text: String,
    },
    ClipboardText {
        text: String,
    },
    GetDisplayScale {
        display_index: u32,
    },
    SetDisplayScale {
        display_index: u32,
        scale_pct: u32,
    },
    GetDisplayModes {
        display_index: u32,
    },
    SetDisplayMode {
        display_index: u32,
        width: u32,
        height: u32,
        refresh_hz: u32,
        restore_on_disconnect: bool,
    },
    SetStreamPreferences {
        max_fps: u32,
        max_bitrate_mbps: u32,
        show_remote_cursor: bool,
    },
}

pub struct WebRtcPeerHandle {
    task: JoinHandle<()>,
}

impl WebRtcPeerHandle {
    pub fn abort(self) {
        self.task.abort();
    }
}

/// 收集适合本地 WebRTC UDP ICE 候选的 IPv4 地址（排除链路本地与多播）。
fn gather_local_candidate_ips(bind_ip: IpAddr) -> Vec<IpAddr> {
    let mut ips = Vec::new();
    if !bind_ip.is_unspecified() {
        ips.push(bind_ip);
    }
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if let IpAddr::V4(v4) = iface.ip() {
                if v4.is_link_local() || v4.is_multicast() || v4.is_unspecified() {
                    continue;
                }
                let ip = IpAddr::V4(v4);
                if !ips.contains(&ip) {
                    ips.push(ip);
                }
            }
        }
    }
    if ips.is_empty() {
        ips.push(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    ips
}

/// 接受浏览器 WebRTC SDP Offer，协商标准 H.264 Video Track + `nn-control` DataChannel，
/// 并启动独立的异步 UDP 媒体/数据转发循环。
pub async fn start_webrtc_peer(
    offer_sdp: &str,
    bind_ip: IpAddr,
    session: Arc<Mutex<ControllerSession>>,
    _session_epoch: u64,
    mut video_rx: broadcast::Receiver<Arc<EncodedAccessUnit>>,
    mut push_rx: broadcast::Receiver<GatewayToBrowserMsg>,
) -> Result<(String, WebRtcPeerHandle), String> {
    let udp_bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
    let socket = UdpSocket::bind(udp_bind)
        .await
        .map_err(|e| format!("绑定 WebRTC UDP 端口失败: {e}"))?;
    let local_port = socket
        .local_addr()
        .map_err(|e| format!("读取 UDP 本地端口失败: {e}"))?
        .port();

    let mut rtc = Rtc::builder()
        .clear_codecs()
        .enable_h264(true)
        .build(Instant::now());

    let candidate_ips = gather_local_candidate_ips(bind_ip);
    let primary_local_addr = SocketAddr::new(candidate_ips[0], local_port);
    for ip in &candidate_ips {
        let sock = SocketAddr::new(*ip, local_port);
        if let Ok(cand) = Candidate::host(sock, "udp") {
            rtc.add_local_candidate(cand);
        }
    }

    let offer = SdpOffer::from_sdp_string(offer_sdp)
        .map_err(|e| format!("解析浏览器 SDP Offer 失败: {e}"))?;
    let answer = rtc
        .sdp_api()
        .accept_offer(offer)
        .map_err(|e| format!("WebRTC 协商 SDP Answer 失败: {e}"))?;
    let answer_sdp = answer.to_sdp_string();

    let fast_input = session.lock().await.create_fast_input_sender();
    let task = tokio::spawn(async move {
        run_webrtc_loop(
            rtc,
            socket,
            primary_local_addr,
            session,
            fast_input,
            &mut video_rx,
            &mut push_rx,
        )
        .await;
    });

    Ok((answer_sdp, WebRtcPeerHandle { task }))
}

struct PeerLoopState {
    video_mid: Option<Mid>,
    video_pt: Option<Pt>,
    control_cid: Option<ChannelId>,
    active_window_epoch: Arc<AtomicU64>,
    active_geometry_epoch: Arc<AtomicU64>,
    input_seq: Arc<AtomicU64>,
    fast_input: FastInputSender,
    dc_out_tx: mpsc::UnboundedSender<GatewayToBrowserMsg>,
    connected: bool,
}

async fn drain_rtc_outputs(
    rtc: &mut Rtc,
    socket: &UdpSocket,
    state: &mut PeerLoopState,
    session: &Arc<Mutex<ControllerSession>>,
) -> Option<Instant> {
    loop {
        match rtc.poll_output() {
            Ok(Output::Timeout(next)) => return Some(next),
            Ok(Output::Transmit(tx)) => {
                let _ = socket.send_to(&tx.contents, tx.destination).await;
            }
            Ok(Output::Event(ev)) => {
                handle_rtc_event(ev, rtc, state, session);
            }
            Err(e) => {
                warn!("str0m poll_output 结束: {e}");
                return None;
            }
        }
    }
}

fn handle_rtc_event(
    ev: Event,
    rtc: &mut Rtc,
    state: &mut PeerLoopState,
    session: &Arc<Mutex<ControllerSession>>,
) {
    match ev {
        Event::Connected => {
            state.connected = true;
            info!("WebRTC 浏览器会话已连通（ICE + DTLS）");
        }
        Event::MediaAdded(m) if m.kind == MediaKind::Video => {
            state.video_mid = Some(m.mid);
            if let Some(writer) = rtc.writer(m.mid) {
                for p in writer.payload_params() {
                    if p.spec().codec == Codec::H264 {
                        state.video_pt = Some(p.pt());
                        info!(mid = ?m.mid, pt = ?p.pt(), "WebRTC H.264 视频轨已就绪");
                        break;
                    }
                }
            }
        }
        Event::KeyframeRequest(_) => {
            let w_epoch = state.active_window_epoch.load(Ordering::Acquire);
            if w_epoch != 0 {
                let sess = Arc::clone(session);
                tokio::spawn(async move {
                    let _ = sess.lock().await.request_keyframe(w_epoch, false).await;
                });
            }
        }
        Event::ChannelOpen(cid, label) => {
            info!(%label, "WebRTC DataChannel 已打开");
            state.control_cid = Some(cid);
        }
        Event::ChannelData(cd) => {
            if let Ok(text) = std::str::from_utf8(&cd.data) {
                if let Ok(cmd) = serde_json::from_str::<BrowserToGatewayMsg>(text) {
                    dispatch_browser_command(
                        cmd,
                        Arc::clone(session),
                        state.fast_input.clone(),
                        Arc::clone(&state.active_window_epoch),
                        Arc::clone(&state.active_geometry_epoch),
                        Arc::clone(&state.input_seq),
                        state.dc_out_tx.clone(),
                    );
                }
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn dispatch_browser_command(
    cmd: BrowserToGatewayMsg,
    session: Arc<Mutex<ControllerSession>>,
    fast_input: FastInputSender,
    active_window_epoch: Arc<AtomicU64>,
    active_geometry_epoch: Arc<AtomicU64>,
    input_seq: Arc<AtomicU64>,
    dc_out_tx: mpsc::UnboundedSender<GatewayToBrowserMsg>,
) {
    // 键鼠/IME 高频事件直接走无锁 FastInputSender 同步投递，无需 spawn 任务或等待 session 锁！
    let fast_action = match &cmd {
        BrowserToGatewayMsg::MouseMove { norm_x, norm_y } => Some(InputAction::MouseMove {
            norm_x: *norm_x,
            norm_y: *norm_y,
        }),
        BrowserToGatewayMsg::MouseDown {
            button,
            norm_x,
            norm_y,
        } => Some(InputAction::MouseDown {
            button: *button,
            norm_x: *norm_x,
            norm_y: *norm_y,
        }),
        BrowserToGatewayMsg::MouseUp {
            button,
            norm_x,
            norm_y,
        } => Some(InputAction::MouseUp {
            button: *button,
            norm_x: *norm_x,
            norm_y: *norm_y,
        }),
        BrowserToGatewayMsg::Scroll {
            delta_x,
            delta_y,
            norm_x,
            norm_y,
        } => Some(InputAction::Scroll {
            delta_x: *delta_x,
            delta_y: *delta_y,
            norm_x: *norm_x,
            norm_y: *norm_y,
        }),
        BrowserToGatewayMsg::KeyDown { code } => keymap::dom_code_to_hid(code)
            .map(|scancode| InputAction::KeyDown { scancode }),
        BrowserToGatewayMsg::KeyUp { code } => keymap::dom_code_to_hid(code)
            .map(|scancode| InputAction::KeyUp { scancode }),
        BrowserToGatewayMsg::HidDown { hid } => Some(InputAction::KeyDown { scancode: *hid }),
        BrowserToGatewayMsg::HidUp { hid } => Some(InputAction::KeyUp { scancode: *hid }),
        BrowserToGatewayMsg::ImeCommit { text } => {
            Some(InputAction::ImeCommit { utf8: text.clone() })
        }
        _ => None,
    };
    if let Some(action) = fast_action {
        let w = active_window_epoch.load(Ordering::Acquire);
        if w != 0 {
            let g = active_geometry_epoch.load(Ordering::Acquire);
            let seq = input_seq.fetch_add(1, Ordering::Relaxed) + 1;
            let _ = fast_input.send_fast(w, g, seq, action);
        }
        return;
    }

    tokio::spawn(async move {
        match cmd {
            BrowserToGatewayMsg::ListWindows => {
                if let Ok(windows) = session.lock().await.list_windows().await {
                    let _ = dc_out_tx.send(GatewayToBrowserMsg::Windows { windows });
                }
            }
            BrowserToGatewayMsg::Subscribe { scope, target_id } => {
                let prev = active_window_epoch.load(Ordering::Acquire);
                if prev != 0 {
                    let _ = session.lock().await.unsubscribe_target(prev).await;
                }
                let share_scope = if scope == "window" {
                    ShareScope::SingleWindow {
                        window_id: target_id,
                    }
                } else {
                    ShareScope::Display {
                        display_id: target_id as u32,
                    }
                };
                // Web 端固定请求 H.264 8-bit 以直接直通 WebRTC 标准视频轨（零二次转码）
                match session
                    .lock()
                    .await
                    .subscribe_target(share_scope, Some(VideoCodec::H264_8Bit))
                    .await
                {
                    Ok((w_epoch, g_epoch, _)) => {
                        active_window_epoch.store(w_epoch, Ordering::Release);
                        active_geometry_epoch.store(g_epoch, Ordering::Release);
                        let _ = dc_out_tx.send(GatewayToBrowserMsg::Subscribed {
                            window_epoch: w_epoch,
                            geometry_epoch: g_epoch,
                        });
                    }
                    Err(e) => {
                        let _ = dc_out_tx.send(GatewayToBrowserMsg::Error {
                            message: format!("订阅远端目标失败: {e}"),
                        });
                    }
                }
            }
            BrowserToGatewayMsg::Unsubscribe { window_epoch } => {
                let _ = session.lock().await.unsubscribe_target(window_epoch).await;
                active_window_epoch.store(0, Ordering::Release);
            }
            BrowserToGatewayMsg::RequestKeyframe => {
                let w = active_window_epoch.load(Ordering::Acquire);
                if w != 0 {
                    let _ = session.lock().await.request_keyframe(w, false).await;
                }
            }
            BrowserToGatewayMsg::ClipboardText { text } => {
                let _ = session.lock().await.send_clipboard_text(text).await;
            }
            BrowserToGatewayMsg::GetDisplayScale { display_index } => {
                if let Ok(info) = session.lock().await.get_display_scale(display_index).await {
                    let _ = dc_out_tx.send(GatewayToBrowserMsg::DisplayScale { info });
                }
            }
            BrowserToGatewayMsg::SetDisplayScale {
                display_index,
                scale_pct,
            } => {
                let res = session
                    .lock()
                    .await
                    .set_display_scale(display_index, scale_pct)
                    .await;
                match res {
                    Ok(info) => {
                        let _ = dc_out_tx.send(GatewayToBrowserMsg::DisplayScale { info });
                        let w = active_window_epoch.load(Ordering::Acquire);
                        if w != 0 {
                            let _ = session.lock().await.request_keyframe(w, false).await;
                        }
                    }
                    Err(e) => {
                        let _ = dc_out_tx.send(GatewayToBrowserMsg::Error {
                            message: format!("调整远端显示缩放失败: {e}"),
                        });
                        if let Ok(info) =
                            session.lock().await.get_display_scale(display_index).await
                        {
                            let _ = dc_out_tx.send(GatewayToBrowserMsg::DisplayScale { info });
                        }
                    }
                }
            }
            BrowserToGatewayMsg::GetDisplayModes { display_index } => {
                if let Ok(info) = session.lock().await.get_display_modes(display_index).await {
                    let _ = dc_out_tx.send(GatewayToBrowserMsg::DisplayModes { info });
                }
            }
            BrowserToGatewayMsg::SetDisplayMode {
                display_index,
                width,
                height,
                refresh_hz,
                restore_on_disconnect,
            } => {
                let res = session
                    .lock()
                    .await
                    .set_display_mode(
                        display_index,
                        width,
                        height,
                        refresh_hz,
                        restore_on_disconnect,
                    )
                    .await;
                match res {
                    Ok(info) => {
                        let _ = dc_out_tx.send(GatewayToBrowserMsg::DisplayModes { info });
                        if let Ok(scale) =
                            session.lock().await.get_display_scale(display_index).await
                        {
                            let _ = dc_out_tx.send(GatewayToBrowserMsg::DisplayScale { info: scale });
                        }
                        let w = active_window_epoch.load(Ordering::Acquire);
                        if w != 0 {
                            let _ = session.lock().await.request_keyframe(w, false).await;
                        }
                    }
                    Err(e) => {
                        let _ = dc_out_tx.send(GatewayToBrowserMsg::Error {
                            message: format!("调整远端分辨率失败: {e}"),
                        });
                        if let Ok(info) =
                            session.lock().await.get_display_modes(display_index).await
                        {
                            let _ = dc_out_tx.send(GatewayToBrowserMsg::DisplayModes { info });
                        }
                    }
                }
            }
            BrowserToGatewayMsg::SetStreamPreferences {
                max_fps,
                max_bitrate_mbps,
                show_remote_cursor,
            } => {
                let _ = session
                    .lock()
                    .await
                    .set_stream_preferences(StreamPreferences {
                        max_fps,
                        max_bitrate_mbps,
                        show_remote_cursor,
                        ..Default::default()
                    })
                    .await;
            }
            _ => {}
        }
    });
}

async fn run_webrtc_loop(
    mut rtc: Rtc,
    socket: UdpSocket,
    local_addr: SocketAddr,
    session: Arc<Mutex<ControllerSession>>,
    fast_input: FastInputSender,
    video_rx: &mut broadcast::Receiver<Arc<EncodedAccessUnit>>,
    push_rx: &mut broadcast::Receiver<GatewayToBrowserMsg>,
) {
    let (dc_out_tx, mut dc_out_rx) = mpsc::unbounded_channel();
    let mut state = PeerLoopState {
        video_mid: None,
        video_pt: None,
        control_cid: None,
        active_window_epoch: Arc::new(AtomicU64::new(0)),
        active_geometry_epoch: Arc::new(AtomicU64::new(1)),
        input_seq: Arc::new(AtomicU64::new(0)),
        fast_input,
        dc_out_tx,
        connected: false,
    };

    let mut udp_buf = vec![0u8; 65_536];
    let Some(mut next_timeout) =
        drain_rtc_outputs(&mut rtc, &socket, &mut state, &session).await
    else {
        return;
    };

    while rtc.is_alive() {
        let now = Instant::now();
        let sleep_dur = next_timeout
            .saturating_duration_since(now)
            .min(Duration::from_millis(50));

        tokio::select! {
            _ = tokio::time::sleep(sleep_dur) => {
                if rtc.handle_input(Input::Timeout(Instant::now())).is_err() {
                    break;
                }
            }
            recv_res = socket.recv_from(&mut udp_buf) => {
                if let Ok((n, src)) = recv_res {
                    if let Ok(rec) = Receive::new(Protocol::Udp, src, local_addr, &udp_buf[..n]) {
                        let _ = rtc.handle_input(Input::Receive(Instant::now(), rec));
                    }
                }
            }
            vid_res = video_rx.recv() => {
                if let Ok(au) = vid_res {
                    let active_w = state.active_window_epoch.load(Ordering::Acquire);
                    if state.connected
                        && au.codec == VideoCodec::H264_8Bit
                        && (active_w == 0 || au.window_epoch == active_w)
                    {
                        if let (Some(mid), Some(pt)) = (state.video_mid, state.video_pt) {
                            if let Some(writer) = rtc.writer(mid) {
                                if let Err(e) = writer.write(
                                    pt,
                                    Instant::now(),
                                    MediaTime::from_micros(au.pts_us),
                                    au.payload.as_ref(),
                                ) {
                                    debug!("写入 WebRTC H.264 帧跳过: {e}");
                                }
                            }
                        }
                    }
                }
            }
            push_res = push_rx.recv() => {
                if let Ok(msg) = push_res {
                    send_dc_json(&mut rtc, state.control_cid, &msg);
                }
            }
            Some(msg) = dc_out_rx.recv() => {
                send_dc_json(&mut rtc, state.control_cid, &msg);
            }
        }

        let Some(t) =
            drain_rtc_outputs(&mut rtc, &socket, &mut state, &session).await
        else {
            break;
        };
        next_timeout = t;
    }

    let prev = state.active_window_epoch.load(Ordering::Acquire);
    if prev != 0 {
        let _ = session.lock().await.unsubscribe_target(prev).await;
    }
    info!("WebRTC 浏览器会话已关闭");
}

fn send_dc_json(rtc: &mut Rtc, cid: Option<ChannelId>, msg: &GatewayToBrowserMsg) {
    let Some(cid) = cid else {
        return;
    };
    if let Ok(json) = serde_json::to_string(msg) {
        if let Some(mut ch) = rtc.channel(cid) {
            let _ = ch.write(false, json.as_bytes());
        }
    }
}

pub fn cursor_shape_name(shape: &SystemCursorShape) -> String {
    match shape {
        SystemCursorShape::IBeam => "ibeam".into(),
        SystemCursorShape::Pointer => "pointer".into(),
        SystemCursorShape::ResizeEW => "resize_ew".into(),
        SystemCursorShape::ResizeNS => "resize_ns".into(),
        SystemCursorShape::Crosshair => "crosshair".into(),
        _ => "arrow".into(),
    }
}
