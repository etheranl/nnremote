//! 跨平台可测的 Windows 应用核心状态机引擎（直连 `nn-core`，零 C-ABI 开销）：
//! - 在 Windows 上由 `WinPlatformDriver` 驱动真实 WGC/DXGI 采集、Media Foundation 硬编硬解、
//!   D3D11 独立任务栏窗口、`SendInput` 与隐私剪贴板；
//! - 在 macOS/Linux 上也可通过内存驱动完整跑通端到端 QUIC 单元测试，确保业务编排零回归。

#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use iroh::EndpointAddr;
use nn_core::audio::{read_audio_packet, AudioPacket};
use nn_core::file_transfer::{default_downloads_dir, receive_file_stream, ReceivedFileInfo};
use nn_core::media::{
    read_video_frame, read_video_segment_header, EncodedAccessUnit, FrameKind,
    NegotiatedVideoProfile, VideoCodec, VideoReceiverHub,
};
use nn_core::proto::{read_control_msg, read_stream_kind, CodecCapabilities, ControlMsg, InputAction, StreamKind};
use nn_core::{
    handle_host_connection, keymap, run_fec_datagram_receiver, ControllerSession, DeviceIdentity,
    DisplayMode, DisplayModesInfo, DisplayScaleInfo, FastInputSender, HostHooks, HostState,
    LogicalRect, NetworkPolicy, NnEndpoint, NnError, PairingTicket, PermissionMask, ShareScope,
    StreamPreferences, SystemCursorShape, TrustStore, WindowNode,
};
use nn_win_platform::{
    AuthorizedControllerView, CursorKind, EncodedPacket, KnownHostView, RemoteInputPacket,
    RemoteWindowEvent, RemoteWindowView, UiCommand, UiSnapshot, WinAppConfig, WinCodecKind,
    WinDisplayMode, WinDisplayModesView, WinDisplayScaleView, WinHwKey, WinPolicyKind, WinRect,
    WinResolutionMode, WinViewScaleMode, WinWindowInfo,
};
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;
use tracing::{info, warn};

/// 平台能力抽象（Windows 真机由 `WinPlatformDriver` 实现，单测可注入内存模拟实现）。
pub trait PlatformDriver: Send + Sync + 'static {
    fn probe_hevc_hardware(&self) -> bool;
    fn list_windows(&self) -> Vec<WinWindowInfo>;
    fn virtual_desktop_rect(&self) -> WinRect;
    fn start_capture(
        &self,
        window_epoch: u64,
        scope: ShareScope,
        codec: WinCodecKind,
        on_packet: Arc<dyn Fn(EncodedPacket) + Send + Sync>,
    );
    fn stop_capture(&self, window_epoch: u64);
    fn stop_all_captures(&self);
    fn request_capture_keyframe(&self, window_epoch: u64);
    fn set_host_bitrate(&self, _bitrate_bps: u32) {}
    fn resize_host_window(&self, hwnd: u64, logical_w: u32, logical_h: u32) -> Option<WinRect>;
    fn get_host_display_scale(&self, display_index: u32) -> WinDisplayScaleView {
        WinDisplayScaleView {
            display_index,
            supported: false,
            ..Default::default()
        }
    }
    fn set_host_display_scale(
        &self,
        display_index: u32,
        _scale_pct: u32,
    ) -> Result<WinDisplayScaleView, String> {
        Err(format!("当前驱动不支持设置显示器 {display_index} 缩放"))
    }
    fn get_host_display_modes(&self, display_index: u32) -> WinDisplayModesView {
        WinDisplayModesView {
            display_index,
            supported: false,
            ..Default::default()
        }
    }
    fn set_host_display_mode(
        &self,
        display_index: u32,
        _width: u32,
        _height: u32,
        _refresh_hz: u32,
        _restore_on_disconnect: bool,
    ) -> Result<WinDisplayModesView, String> {
        Err(format!("当前驱动不支持设置显示器 {display_index} 分辨率"))
    }
    fn restore_host_displays(&self) {}
    fn set_host_stream_prefs(&self, _prefs: StreamPreferences) {}
    fn local_client_resolution(&self) -> (u32, u32) {
        (1920, 1080)
    }
    fn set_remote_view_scale_mode(&self, _mode: WinViewScaleMode) {}
    fn inject_host_input(&self, target_rect: WinRect, target_hwnd: Option<u64>, action: &InputAction);
    fn release_host_keys(&self, keys: &[WinHwKey]);

    fn start_host_clipboard(&self, on_text: Arc<dyn Fn(String) + Send + Sync>);
    fn stop_host_clipboard(&self);
    fn apply_host_clipboard(&self, text: &str);

    fn open_remote_window(
        &self,
        window_epoch: u64,
        title: String,
        width: u32,
        height: u32,
        on_event: Arc<dyn Fn(RemoteWindowEvent) + Send + Sync>,
    ) -> Result<(), String>;
    fn push_encoded_video_to_window(&self, au: &EncodedAccessUnit) -> bool;
    fn set_remote_cursor(&self, cursor: CursorKind, visible: bool, captured_in_video: bool);
    fn close_remote_window(&self, window_epoch: u64);
    fn close_all_remote_windows(&self);

    fn start_ctrl_clipboard(&self, on_text: Arc<dyn Fn(String) + Send + Sync>);
    fn stop_ctrl_clipboard(&self);
    fn apply_ctrl_clipboard(&self, text: &str);

    fn start_host_audio(&self, _on_pcm: Arc<dyn Fn(u64, u32, u8, Vec<i16>) + Send + Sync>) {}
    fn stop_host_audio(&self) {}
    fn play_ctrl_audio(&self, _pcm: Vec<i16>) {}
    fn set_ctrl_audio_muted(&self, _muted: bool) {}
    fn stop_ctrl_audio(&self) {}
}

#[derive(Debug, Clone)]
struct HostTargetRecord {
    hwnd: Option<u64>,
    rect: WinRect,
}

struct ActiveHost {
    endpoint: NnEndpoint,
    state: Arc<Mutex<HostState>>,
    accept_task: JoinHandle<()>,
    targets: Arc<StdMutex<HashMap<u64, HostTargetRecord>>>,
}

struct ActiveController {
    endpoint: NnEndpoint,
    session: Arc<Mutex<ControllerSession>>,
    fast_input: FastInputSender,
    rx_task: JoinHandle<()>,
    telemetry_task: JoinHandle<()>,
    window_geometry_epochs: Arc<StdMutex<HashMap<u64, u64>>>,
    input_seq: Arc<AtomicU64>,
}

pub struct AppEngine<D: PlatformDriver> {
    data_root: PathBuf,
    driver: Arc<D>,
    on_snapshot: Arc<dyn Fn(UiSnapshot) + Send + Sync>,
    event_tx: mpsc::UnboundedSender<EngineEvent>,
    config: WinAppConfig,
    clipboard_enabled: Arc<AtomicBool>,
    audio_enabled: Arc<AtomicBool>,
    auto_reconnect: Arc<AtomicBool>,
    active_persisted_target: Option<(NetworkPolicy, String)>,
    reconnect_task: Option<JoinHandle<()>>,
    host: Option<ActiveHost>,
    controller: Option<ActiveController>,
    snapshot: UiSnapshot,
    resize_req_id: u64,
}

pub enum EngineEvent {
    Ui(UiCommand),
    RemoteWindow(RemoteWindowEvent),
    HostClipboardLocal(String),
    CtrlClipboardLocal(String),
    CtrlClipboardRemote(String),
    FileReceived(String),
    ControllerDropped,
    ReconnectTick { attempt: u32 },
    PathBadgeUpdated(String),
    RefreshHostAcl,
}

struct EngineHostHooks<D: PlatformDriver> {
    driver: Arc<D>,
    video_tx: tokio::sync::broadcast::Sender<Arc<EncodedAccessUnit>>,
    targets: Arc<StdMutex<HashMap<u64, HostTargetRecord>>>,
    clipboard_enabled: Arc<AtomicBool>,
    event_tx: mpsc::UnboundedSender<EngineEvent>,
    window_snapshot: Arc<StdMutex<Vec<WinWindowInfo>>>,
    segment_seq: Arc<AtomicU64>,
    frame_seq: Arc<AtomicU64>,
}

impl<D: PlatformDriver> HostHooks for EngineHostHooks<D> {
    fn on_subscribe(
        &self,
        window_epoch: u64,
        scope: ShareScope,
        profile: &NegotiatedVideoProfile,
    ) {
        let _ = self.event_tx.send(EngineEvent::RefreshHostAcl);

        let target_rec = match scope {
            ShareScope::SingleWindow { window_id } => {
                let found = self
                    .window_snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .find(|w| w.hwnd == window_id)
                    .cloned();
                let rect = found
                    .map(|w| w.rect)
                    .unwrap_or_else(|| self.driver.virtual_desktop_rect());
                HostTargetRecord {
                    hwnd: Some(window_id),
                    rect,
                }
            }
            ShareScope::Display { .. } | ShareScope::AuthorizedApp { .. } => HostTargetRecord {
                hwnd: None,
                rect: self.driver.virtual_desktop_rect(),
            },
        };
        self.targets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(window_epoch, target_rec);

        let win_codec = match profile.codec {
            VideoCodec::H264_8Bit => WinCodecKind::H264,
            VideoCodec::Hevc8BitMain | VideoCodec::Hevc10BitMain10 => WinCodecKind::Hevc,
        };
        let video_tx = self.video_tx.clone();
        let seg_seq = Arc::clone(&self.segment_seq);
        let frm_seq = Arc::clone(&self.frame_seq);
        let current_seg = Arc::new(AtomicU64::new(0));

        self.driver.start_capture(
            window_epoch,
            scope,
            win_codec,
            Arc::new(move |pkt: EncodedPacket| {
                let seg_id = if pkt.is_idr || current_seg.load(Ordering::Acquire) == 0 {
                    let next = seg_seq.fetch_add(1, Ordering::AcqRel) + 1;
                    current_seg.store(next, Ordering::Release);
                    next
                } else {
                    current_seg.load(Ordering::Acquire)
                };
                let fseq = frm_seq.fetch_add(1, Ordering::AcqRel) + 1;
                let au = Arc::new(EncodedAccessUnit {
                    window_epoch,
                    geometry_epoch: 1,
                    codec_config_gen: 1,
                    segment_id: seg_id,
                    frame_seq: fseq,
                    pts_us: pkt.pts_us,
                    codec: match pkt.codec {
                        WinCodecKind::H264 => VideoCodec::H264_8Bit,
                        WinCodecKind::Hevc => VideoCodec::Hevc8BitMain,
                    },
                    kind: if pkt.is_idr {
                        FrameKind::IdrWithConfig
                    } else {
                        FrameKind::Predicted
                    },
                    coded_width: pkt.coded_width,
                    coded_height: pkt.coded_height,
                    visible_width: pkt.visible_width,
                    visible_height: pkt.visible_height,
                    payload: pkt.annex_b,
                });
                // 100% 无锁广播：绝不因控制 RPC 持锁而丢弃已编码帧
                let _ = video_tx.send(au);
            }),
        );
    }

    fn on_unsubscribe(&self, window_epoch: u64) {
        self.driver.stop_capture(window_epoch);
        self.targets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&window_epoch);
    }

    fn on_resize(&self, window_epoch: u64, logical_width: u32, logical_height: u32) {
        let hwnd_opt = self
            .targets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&window_epoch)
            .and_then(|t| t.hwnd);
        if let Some(hwnd) = hwnd_opt {
            if let Some(new_rect) = self
                .driver
                .resize_host_window(hwnd, logical_width, logical_height)
            {
                if let Some(entry) = self
                    .targets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_mut(&window_epoch)
                {
                    entry.rect = new_rect;
                }
            }
        }
    }

    fn on_keyframe_requested(&self, window_epoch: u64, _due_to_congestion: bool) {
        self.driver.request_capture_keyframe(window_epoch);
    }

    fn on_input(&self, window_epoch: u64, _geometry_epoch: u64, action: &InputAction) {
        let rec = self
            .targets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&window_epoch)
            .cloned()
            .unwrap_or(HostTargetRecord {
                hwnd: None,
                rect: self.driver.virtual_desktop_rect(),
            });
        self.driver.inject_host_input(rec.rect, rec.hwnd, action);
    }

    fn on_release_keys(&self, scancodes: &[u32]) {
        let keys: Vec<WinHwKey> = scancodes
            .iter()
            .filter_map(|&hid| keymap::hid_to_win_key(hid))
            .map(|k| WinHwKey {
                vk: k.vk,
                scan: k.scan,
                extended: k.extended,
            })
            .collect();
        self.driver.release_host_keys(&keys);
    }

    fn on_clipboard_text(&self, text_utf8: &str) {
        if self.clipboard_enabled.load(Ordering::Relaxed) {
            self.driver.apply_host_clipboard(text_utf8);
        }
    }

    fn on_bitrate_target(&self, bitrate_bps: u32, _fec_redundancy_pct: u8) {
        self.driver.set_host_bitrate(bitrate_bps);
    }

    fn on_file_received(&self, info: &ReceivedFileInfo) {
        let _ = self.event_tx.send(EngineEvent::FileReceived(format!(
            "{} ({} KB) -> {}",
            info.filename,
            info.total_bytes / 1024,
            info.saved_path.display()
        )));
    }

    fn on_get_display_scale(&self, display_index: u32) -> DisplayScaleInfo {
        let v = self.driver.get_host_display_scale(display_index);
        DisplayScaleInfo {
            display_index: v.display_index,
            supported: v.supported,
            current_scale_pct: v.current_scale_pct,
            recommended_scale_pct: v.recommended_scale_pct,
            supported_scales_pct: v.supported_scales_pct,
        }
    }

    fn on_set_display_scale(
        &self,
        display_index: u32,
        scale_pct: u32,
    ) -> nn_core::Result<DisplayScaleInfo> {
        let v = self
            .driver
            .set_host_display_scale(display_index, scale_pct)
            .map_err(NnError::Protocol)?;
        Ok(DisplayScaleInfo {
            display_index: v.display_index,
            supported: v.supported,
            current_scale_pct: v.current_scale_pct,
            recommended_scale_pct: v.recommended_scale_pct,
            supported_scales_pct: v.supported_scales_pct,
        })
    }

    fn on_get_display_modes(&self, display_index: u32) -> DisplayModesInfo {
        let v = self.driver.get_host_display_modes(display_index);
        DisplayModesInfo {
            display_index: v.display_index,
            supported: v.supported,
            current_width: v.current_width,
            current_height: v.current_height,
            current_refresh_hz: v.current_refresh_hz,
            native_width: v.native_width,
            native_height: v.native_height,
            modes: v
                .modes
                .into_iter()
                .map(|m| DisplayMode {
                    width: m.width,
                    height: m.height,
                    refresh_hz: m.refresh_hz,
                })
                .collect(),
        }
    }

    fn on_set_display_mode(
        &self,
        display_index: u32,
        width: u32,
        height: u32,
        refresh_hz: u32,
        restore_on_disconnect: bool,
    ) -> nn_core::Result<DisplayModesInfo> {
        let v = self
            .driver
            .set_host_display_mode(display_index, width, height, refresh_hz, restore_on_disconnect)
            .map_err(NnError::Protocol)?;
        Ok(DisplayModesInfo {
            display_index: v.display_index,
            supported: v.supported,
            current_width: v.current_width,
            current_height: v.current_height,
            current_refresh_hz: v.current_refresh_hz,
            native_width: v.native_width,
            native_height: v.native_height,
            modes: v
                .modes
                .into_iter()
                .map(|m| DisplayMode {
                    width: m.width,
                    height: m.height,
                    refresh_hz: m.refresh_hz,
                })
                .collect(),
        })
    }

    fn on_set_stream_preferences(&self, prefs: StreamPreferences) {
        self.driver.set_host_stream_prefs(prefs);
    }

    fn on_session_disconnected(&self) {
        self.driver.restore_host_displays();
    }
}

pub fn build_network_policy(kind: WinPolicyKind, relay_url: &str) -> NetworkPolicy {
    match kind {
        WinPolicyKind::PublicP2P => NetworkPolicy::PublicP2P,
        WinPolicyKind::TailnetOnly => NetworkPolicy::TailnetOnly,
        WinPolicyKind::LanAndTailnet => NetworkPolicy::LanAndTailnet,
        WinPolicyKind::AllowSelfHostedWan => {
            let trimmed = relay_url.trim();
            let relays = if trimmed.is_empty() {
                Vec::new()
            } else {
                vec![trimmed.to_string()]
            };
            NetworkPolicy::AllowSelfHostedWan { relay_urls: relays }
        }
    }
}

fn to_win_display_modes_view(info: DisplayModesInfo) -> WinDisplayModesView {
    WinDisplayModesView {
        display_index: info.display_index,
        supported: info.supported,
        current_width: info.current_width,
        current_height: info.current_height,
        current_refresh_hz: info.current_refresh_hz,
        native_width: info.native_width,
        native_height: info.native_height,
        modes: info
            .modes
            .into_iter()
            .map(|m| WinDisplayMode {
                width: m.width,
                height: m.height,
                refresh_hz: m.refresh_hz,
            })
            .collect(),
    }
}

fn to_window_nodes(infos: &[WinWindowInfo]) -> Vec<WindowNode> {
    infos
        .iter()
        .map(|w| WindowNode {
            window_id: w.hwnd,
            window_epoch: w.hwnd.max(1),
            owner_window_id: w.owner_hwnd,
            app_pid: w.pid,
            title: w.title.clone(),
            logical_rect: LogicalRect {
                x: w.rect.x,
                y: w.rect.y,
                width: w.rect.width,
                height: w.rect.height,
            },
            backing_scale: w.scale,
            minimized: w.minimized,
            protected_content: w.protected_content,
            modal_blocked_by: None,
        })
        .collect()
}

fn to_remote_views(nodes: &[WindowNode]) -> Vec<RemoteWindowView> {
    nodes
        .iter()
        .map(|n| RemoteWindowView {
            window_id: n.window_id,
            title: n.title.clone(),
            width: n.logical_rect.width,
            height: n.logical_rect.height,
            minimized: n.minimized,
            protected_content: n.protected_content,
        })
        .collect()
}

impl<D: PlatformDriver> AppEngine<D> {
    pub fn new(
        data_root: PathBuf,
        driver: Arc<D>,
        on_snapshot: Arc<dyn Fn(UiSnapshot) + Send + Sync>,
    ) -> (Self, mpsc::UnboundedSender<EngineEvent>, mpsc::UnboundedReceiver<EngineEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let cfg = WinAppConfig::load_or_default(&data_root);
        driver.set_remote_view_scale_mode(cfg.view_scale_mode);
        let mut engine = Self {
            data_root,
            driver,
            on_snapshot,
            event_tx: tx.clone(),
            clipboard_enabled: Arc::new(AtomicBool::new(cfg.clipboard_sync)),
            audio_enabled: Arc::new(AtomicBool::new(cfg.audio_enabled)),
            auto_reconnect: Arc::new(AtomicBool::new(cfg.auto_reconnect)),
            active_persisted_target: None,
            reconnect_task: None,
            host: None,
            controller: None,
            snapshot: UiSnapshot {
                host_udp_port: cfg.host_udp_port,
                audio_enabled: cfg.audio_enabled,
                auto_reconnect: cfg.auto_reconnect,
                auto_start_host: cfg.auto_start_host,
                resolution_mode: cfg.resolution_mode,
                restore_display_on_disconnect: cfg.restore_display_on_disconnect,
                view_scale_mode: cfg.view_scale_mode,
                target_fps: cfg.target_fps,
                max_bitrate_mbps: cfg.max_bitrate_mbps,
                show_remote_cursor: cfg.show_remote_cursor,
                status_text: "就绪".into(),
                ..Default::default()
            },
            config: cfg,
            resize_req_id: 0,
        };
        engine.reload_known_hosts();
        (engine, tx, rx)
    }

    pub fn initial_snapshot(&self) -> UiSnapshot {
        self.snapshot.clone()
    }

    fn host_dir(&self) -> PathBuf {
        self.data_root.join("host")
    }

    fn ctrl_dir(&self) -> PathBuf {
        self.data_root.join("controller")
    }

    fn emit_snapshot(&self) {
        (self.on_snapshot)(self.snapshot.clone());
    }

    fn reload_known_hosts(&mut self) {
        if let Ok(store) = TrustStore::load_or_default(&self.ctrl_dir()) {
            self.snapshot.known_hosts = store
                .known_hosts()
                .map(|h| KnownHostView {
                    host_id: h.host_id.clone(),
                    label: h.label.clone(),
                })
                .collect();
        }
    }

    async fn reload_authorized_controllers(&mut self) {
        if let Some(ref h) = self.host {
            let guard = h.state.lock().await;
            self.snapshot.authorized_controllers = guard
                .trust
                .authorized_controllers()
                .map(|c| AuthorizedControllerView {
                    controller_id: c.controller_id.clone(),
                    label: c.label.clone(),
                    revoked: c.revoked,
                })
                .collect();
        } else {
            self.snapshot.authorized_controllers.clear();
        }
    }

    /// 消费单条事件（返回 `false` 表示收到 `Shutdown` 应退出主循环）。
    pub async fn handle_event(&mut self, ev: EngineEvent) -> bool {
        match ev {
            EngineEvent::Ui(cmd) => match cmd {
                UiCommand::StartHost {
                    policy,
                    relay_url,
                    udp_port,
                    read_only,
                    clipboard_sync,
                } => {
                    self.clipboard_enabled.store(clipboard_sync, Ordering::Relaxed);
                    self.config.policy = policy;
                    self.config.relay_url = relay_url.clone();
                    self.config.host_udp_port = udp_port;
                    self.config.clipboard_sync = clipboard_sync;
                    self.config.save(&self.data_root);
                    let np = build_network_policy(policy, &relay_url);
                    self.start_host_with_policy_and_port(np, udp_port, read_only).await;
                }
                UiCommand::StopHost => {
                    self.stop_host().await;
                }
                UiCommand::ReissueTicket { read_only } => {
                    self.reissue_ticket(read_only).await;
                }
                UiCommand::RefreshHostWindows => {
                    self.refresh_host_windows().await;
                }
                UiCommand::RevokeController { controller_id } => {
                    self.revoke_controller(&controller_id).await;
                }
                UiCommand::ConnectWithTicket {
                    policy,
                    relay_url,
                    ticket,
                    clipboard_sync,
                } => {
                    self.clipboard_enabled.store(clipboard_sync, Ordering::Relaxed);
                    let np = build_network_policy(policy, &relay_url);
                    self.connect_with_ticket(np, &ticket).await;
                }
                UiCommand::ConnectPersisted {
                    policy,
                    relay_url,
                    host_id,
                    clipboard_sync,
                } => {
                    self.clipboard_enabled.store(clipboard_sync, Ordering::Relaxed);
                    let np = build_network_policy(policy, &relay_url);
                    self.connect_persisted(np, &host_id).await;
                }
                UiCommand::DisconnectController => {
                    self.disconnect_controller().await;
                }
                UiCommand::RefreshRemoteWindows => {
                    self.refresh_remote_windows().await;
                }
                UiCommand::OpenRemoteWindow {
                    window_id,
                    title,
                    width,
                    height,
                } => {
                    self.open_target(
                        ShareScope::SingleWindow { window_id },
                        format!("[远端] {title}"),
                        width,
                        height,
                    )
                    .await;
                }
                UiCommand::OpenFullDisplay => {
                    self.open_target(
                        ShareScope::Display { display_id: 0 },
                        "[远端整屏桌面]".into(),
                        1280,
                        800,
                    )
                    .await;
                }
                UiCommand::SetClipboardSync(enabled) => {
                    self.clipboard_enabled.store(enabled, Ordering::Relaxed);
                    self.config.clipboard_sync = enabled;
                    self.config.save(&self.data_root);
                    self.snapshot.status_text = if enabled {
                        "已开启双向剪贴板同步（自动跳过密码管理器隐私项）".into()
                    } else {
                        "已暂停双向剪贴板同步".into()
                    };
                    self.emit_snapshot();
                }
                UiCommand::SetAudioEnabled(enabled) => {
                    self.audio_enabled.store(enabled, Ordering::Relaxed);
                    self.driver.set_ctrl_audio_muted(!enabled);
                    self.config.audio_enabled = enabled;
                    self.config.save(&self.data_root);
                    self.snapshot.audio_enabled = enabled;
                    self.snapshot.status_text = if enabled {
                        "已开启系统音频传输（48 kHz IMA-ADPCM + 静音抑制）".into()
                    } else {
                        "已静音系统音频".into()
                    };
                    self.emit_snapshot();
                }
                UiCommand::SetAutoReconnect(enabled) => {
                    self.auto_reconnect.store(enabled, Ordering::Relaxed);
                    self.config.auto_reconnect = enabled;
                    self.config.save(&self.data_root);
                    self.snapshot.auto_reconnect = enabled;
                    self.emit_snapshot();
                }
                UiCommand::SetAutoStartHost(enabled) => {
                    self.config.auto_start_host = enabled;
                    self.config.save(&self.data_root);
                    self.snapshot.auto_start_host = enabled;
                    self.emit_snapshot();
                }
                UiCommand::SendFile { path } => {
                    self.send_file_to_remote(&path).await;
                }
                UiCommand::SetRemoteDisplayScale {
                    display_index,
                    scale_pct,
                } => {
                    self.set_remote_display_scale(display_index, scale_pct)
                        .await;
                }
                UiCommand::SetRemoteDisplayMode {
                    display_index,
                    width,
                    height,
                    refresh_hz,
                    restore_on_disconnect,
                } => {
                    self.set_remote_display_mode(
                        display_index,
                        width,
                        height,
                        refresh_hz,
                        restore_on_disconnect,
                    )
                    .await;
                }
                UiCommand::MatchClientResolution => {
                    let (w, h) = self.driver.local_client_resolution();
                    let restore = self.config.restore_display_on_disconnect;
                    let fps = self.config.target_fps;
                    self.set_remote_display_mode(0, w, h, fps, restore).await;
                }
                UiCommand::SetSessionDisplayPrefs {
                    resolution_mode,
                    restore_on_disconnect,
                    view_scale_mode,
                    target_fps,
                    max_bitrate_mbps,
                    show_remote_cursor,
                } => {
                    self.config.resolution_mode = resolution_mode;
                    self.config.restore_display_on_disconnect = restore_on_disconnect;
                    self.config.view_scale_mode = view_scale_mode;
                    self.config.target_fps = target_fps;
                    self.config.max_bitrate_mbps = max_bitrate_mbps;
                    self.config.show_remote_cursor = show_remote_cursor;
                    self.config.save(&self.data_root);
                    self.snapshot.resolution_mode = resolution_mode;
                    self.snapshot.restore_display_on_disconnect = restore_on_disconnect;
                    self.snapshot.view_scale_mode = view_scale_mode;
                    self.snapshot.target_fps = target_fps;
                    self.snapshot.max_bitrate_mbps = max_bitrate_mbps;
                    self.snapshot.show_remote_cursor = show_remote_cursor;
                    self.driver.set_remote_view_scale_mode(view_scale_mode);
                    if let Some(ref c) = self.controller {
                        let _ = c
                            .session
                            .lock()
                            .await
                            .set_stream_preferences(StreamPreferences {
                                max_fps: target_fps,
                                max_bitrate_mbps,
                                show_remote_cursor,
                            })
                            .await;
                    }
                    self.emit_snapshot();
                }
                UiCommand::Shutdown => {
                    self.disconnect_controller().await;
                    self.stop_host().await;
                    return false;
                }
            },
            EngineEvent::RemoteWindow(wev) => self.handle_remote_window_event(wev).await,
            EngineEvent::HostClipboardLocal(text) => {
                if self.clipboard_enabled.load(Ordering::Relaxed) {
                    if let Some(ref h) = self.host {
                        h.state.lock().await.publish_clipboard_text(text);
                    }
                }
            }
            EngineEvent::CtrlClipboardLocal(text) => {
                if self.clipboard_enabled.load(Ordering::Relaxed) {
                    if let Some(ref c) = self.controller {
                        let _ = c.session.lock().await.send_clipboard_text(text).await;
                    }
                }
            }
            EngineEvent::CtrlClipboardRemote(text) => {
                if self.clipboard_enabled.load(Ordering::Relaxed) {
                    self.driver.apply_ctrl_clipboard(&text);
                }
            }
            EngineEvent::FileReceived(summary) => {
                self.snapshot.last_received_file = Some(summary.clone());
                self.snapshot.status_text = format!("已接收加密文件: {summary}");
                self.emit_snapshot();
            }
            EngineEvent::ControllerDropped => {
                self.handle_unexpected_drop().await;
            }
            EngineEvent::ReconnectTick { attempt } => {
                if self.snapshot.reconnecting {
                    if let Some((policy, host_id)) = self.active_persisted_target.clone() {
                        self.snapshot.status_text = format!("网络波动，正在自动重连（第 {attempt} 次）...");
                        self.emit_snapshot();
                        if !self.try_reconnect_once(policy, &host_id).await {
                            self.schedule_reconnect_attempt(attempt + 1);
                        }
                    }
                }
            }
            EngineEvent::PathBadgeUpdated(badge) => {
                self.snapshot.path_badge = badge;
                if let Some(ref c) = self.controller {
                    let paths = c.session.lock().await.paths();
                    let diag = c.endpoint.nat_diagnostics(Some(&paths));
                    self.snapshot.ctrl_nat_diag_code = diag.diag_code;
                }
                self.emit_snapshot();
            }
            EngineEvent::RefreshHostAcl => {
                self.reload_authorized_controllers().await;
                if let Some(ref h) = self.host {
                    let diag = h.endpoint.nat_diagnostics(None);
                    self.snapshot.host_udp_port = diag.local_udp_port;
                    self.snapshot.host_nat_diag_code = diag.diag_code;
                    self.snapshot.host_portmapper_enabled = diag.portmapper_enabled;
                }
                self.emit_snapshot();
            }
        }
        true
    }

    pub async fn start_host_with_policy_and_port(
        &mut self,
        policy: NetworkPolicy,
        udp_port: u16,
        read_only: bool,
    ) {
        self.stop_host().await;
        let dir = self.host_dir();
        let identity = match DeviceIdentity::load_or_create(&dir) {
            Ok(id) => id,
            Err(e) => {
                self.snapshot.status_text = format!("加载 Host 身份失败: {e}");
                self.emit_snapshot();
                return;
            }
        };
        let trust = TrustStore::load_or_default(&dir).unwrap_or_default();
        let endpoint = match NnEndpoint::bind_with_port(&identity, policy, udp_port).await {
            Ok(ep) => ep,
            Err(e) => {
                self.snapshot.status_text = format!("Host 启动失败: {e}");
                self.emit_snapshot();
                return;
            }
        };
        let initial_diag = endpoint.nat_diagnostics(None);
        self.snapshot.host_udp_port = initial_diag.local_udp_port;
        self.snapshot.host_nat_diag_code = initial_diag.diag_code;
        self.snapshot.host_portmapper_enabled = initial_diag.portmapper_enabled;

        let hevc_ok = self.driver.probe_hevc_hardware();
        let host_windows = self.driver.list_windows();
        let window_snapshot = Arc::new(StdMutex::new(host_windows.clone()));
        let targets = Arc::new(StdMutex::new(HashMap::new()));

        let mut host_state = HostState::new(endpoint.id(), trust);
        host_state.trust_save_dir = Some(dir.clone());
        host_state.host_capabilities = CodecCapabilities {
            h264_8bit: true,
            hevc_8bit_main: hevc_ok,
            hevc_10bit_main10: false,
            max_width: 3840,
            max_height: 2160,
            max_fps: 120,
        };
        host_state.windows = to_window_nodes(&host_windows);

        let video_tx = host_state.video_sender();
        let state = Arc::new(Mutex::new(host_state));
        let hooks = Arc::new(EngineHostHooks {
            driver: Arc::clone(&self.driver),
            video_tx,
            targets: Arc::clone(&targets),
            clipboard_enabled: Arc::clone(&self.clipboard_enabled),
            event_tx: self.event_tx.clone(),
            window_snapshot,
            segment_seq: Arc::new(AtomicU64::new(0)),
            frame_seq: Arc::new(AtomicU64::new(0)),
        });
        state.lock().await.hooks = Some(hooks);

        let perms = if read_only {
            PermissionMask::READ_ONLY
        } else {
            PermissionMask::FULL_CONTROL
        };
        let ticket_str = match endpoint.issue_ticket(300, perms) {
            Ok(ticket) => {
                let encoded = ticket.encode().unwrap_or_default();
                state.lock().await.tickets.register(ticket);
                encoded
            }
            Err(_) => String::new(),
        };

        let ep_accept = endpoint.endpoint().clone();
        let st_accept = Arc::clone(&state);
        let save_dir = dir;
        let ev_tx = self.event_tx.clone();
        let accept_task = tokio::spawn(async move {
            while let Some(incoming) = ep_accept.accept().await {
                let st = Arc::clone(&st_accept);
                let d = save_dir.clone();
                let tx = ev_tx.clone();
                tokio::spawn(async move {
                    if let Ok(conn) = incoming.await {
                        let _ = tx.send(EngineEvent::RefreshHostAcl);
                        if handle_host_connection(conn, Arc::clone(&st)).await.is_ok() {
                            let snap = st.lock().await.trust.clone();
                            let _ = snap.save(&d);
                        }
                        let _ = tx.send(EngineEvent::RefreshHostAcl);
                    }
                });
            }
        });

        let clip_tx = self.event_tx.clone();
        self.driver.start_host_clipboard(Arc::new(move |text| {
            let _ = clip_tx.send(EngineEvent::HostClipboardLocal(text));
        }));

        let audio_tx = state.lock().await.audio_sender();
        let audio_flag = Arc::clone(&self.audio_enabled);
        self.driver.start_host_audio(Arc::new(move |pts_us, sr, ch, pcm| {
            if !audio_flag.load(Ordering::Relaxed) {
                return;
            }
            if let Some(pkt) = AudioPacket::encode_pcm_if_audible(pts_us, sr, ch, &pcm) {
                let _ = audio_tx.send(Arc::new(pkt));
            }
        }));

        self.snapshot.host_running = true;
        self.snapshot.host_endpoint_id = endpoint.id().to_string();
        self.snapshot.current_ticket = ticket_str;
        self.snapshot.status_text = format!(
            "Host 已启动（HEVC={}，发现 {} 个窗口）",
            if hevc_ok { "硬件支持" } else { "H.264 兜底" },
            host_windows.len()
        );

        self.host = Some(ActiveHost {
            endpoint,
            state,
            accept_task,
            targets,
        });
        self.reload_authorized_controllers().await;
        self.emit_snapshot();
        info!("Windows Host 启动完成");
    }

    pub async fn stop_host(&mut self) {
        self.driver.stop_host_audio();
        self.driver.stop_host_clipboard();
        self.driver.stop_all_captures();
        self.driver.restore_host_displays();
        if let Some(h) = self.host.take() {
            h.accept_task.abort();
            h.targets.lock().unwrap_or_else(|e| e.into_inner()).clear();
            h.endpoint.close().await;
        }
        self.snapshot.host_running = false;
        self.snapshot.current_ticket.clear();
        self.snapshot.authorized_controllers.clear();
        self.snapshot.status_text = "Host 已停止".into();
        self.emit_snapshot();
    }

    async fn reissue_ticket(&mut self, read_only: bool) {
        let Some(ref h) = self.host else {
            return;
        };
        let perms = if read_only {
            PermissionMask::READ_ONLY
        } else {
            PermissionMask::FULL_CONTROL
        };
        if let Ok(ticket) = h.endpoint.issue_ticket(300, perms) {
            if let Ok(encoded) = ticket.encode() {
                h.state.lock().await.tickets.replace_active(ticket);
                self.snapshot.current_ticket = encoded;
                self.snapshot.status_text = "已换发新连接码（旧码已作废，300 秒有效）".into();
                self.emit_snapshot();
            }
        }
    }

    async fn refresh_host_windows(&mut self) {
        let Some(ref h) = self.host else {
            return;
        };
        let wins = self.driver.list_windows();
        let count = wins.len();
        h.state.lock().await.windows = to_window_nodes(&wins);
        self.reload_authorized_controllers().await;
        self.snapshot.status_text = format!("已刷新本机可共享窗口（{count} 个）");
        self.emit_snapshot();
    }

    async fn revoke_controller(&mut self, controller_id: &str) {
        let Some(ref h) = self.host else {
            return;
        };
        let Ok(id) = controller_id.parse() else {
            return;
        };
        let revoked = {
            let mut guard = h.state.lock().await;
            let ok = guard.trust.revoke_controller(&id);
            if ok {
                let _ = guard.trust.save(&self.host_dir());
            }
            ok
        };
        if revoked {
            self.reload_authorized_controllers().await;
            self.snapshot.status_text = format!(
                "已撤销控制端授权: {}...",
                &controller_id[..controller_id.len().min(12)]
            );
            self.emit_snapshot();
        }
    }

    pub async fn connect_with_ticket(&mut self, policy: NetworkPolicy, ticket_str: &str) {
        self.disconnect_controller().await;
        let ticket = match PairingTicket::decode(ticket_str) {
            Ok(t) => t,
            Err(e) => {
                self.snapshot.status_text = format!("票据格式无效: {e}");
                self.emit_snapshot();
                return;
            }
        };
        let dir = self.ctrl_dir();
        let identity = match DeviceIdentity::load_or_create(&dir) {
            Ok(id) => id,
            Err(e) => {
                self.snapshot.status_text = format!("加载控制端身份失败: {e}");
                self.emit_snapshot();
                return;
            }
        };
        let endpoint = match NnEndpoint::bind(&identity, policy).await {
            Ok(ep) => ep,
            Err(e) => {
                self.snapshot.status_text = format!("绑定本地网络失败: {e}");
                self.emit_snapshot();
                return;
            }
        };
        let label = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "Windows-NNRemote".into());

        match ControllerSession::connect_with_ticket(
            &endpoint,
            &ticket,
            label,
            PermissionMask::FULL_CONTROL,
        )
        .await
        {
            Ok(session) => {
                if let Ok(host_id) = ticket.host_endpoint_id() {
                    let mut store = TrustStore::load_or_default(&dir).unwrap_or_default();
                    let host_label = format!("Host-{}", &ticket.host_id[..ticket.host_id.len().min(8)]);
                    store.upsert_known_host(
                        host_id,
                        host_label,
                        ticket.direct_addrs.clone(),
                        ticket.relay_urls.clone(),
                    );
                    let _ = store.save(&dir);
                    self.active_persisted_target = Some((endpoint.policy().clone(), host_id.to_string()));
                }
                self.reload_known_hosts();
                self.attach_controller_session(endpoint, session).await;
            }
            Err(e) => {
                endpoint.close().await;
                self.snapshot.status_text = format!("连接 Host 失败: {e}");
                self.emit_snapshot();
            }
        }
    }

    pub async fn connect_persisted(&mut self, policy: NetworkPolicy, host_id_str: &str) {
        self.disconnect_controller().await;
        let dir = self.ctrl_dir();
        let Ok(host_id) = host_id_str.parse() else {
            self.snapshot.status_text = "无效的 Host EndpointId".into();
            self.emit_snapshot();
            return;
        };
        let store = TrustStore::load_or_default(&dir).unwrap_or_default();
        let Some(rec) = store.get_known_host(&host_id).cloned() else {
            self.snapshot.status_text = "未在出站记录中找到该主机".into();
            self.emit_snapshot();
            return;
        };
        let mut target = EndpointAddr::new(host_id);
        for sock in &rec.direct_addrs {
            target = target.with_ip_addr(*sock);
        }
        for url in &rec.relay_urls {
            if let Ok(parsed) = url.parse() {
                target = target.with_relay_url(parsed);
            }
        }

        let identity = match DeviceIdentity::load_or_create(&dir) {
            Ok(id) => id,
            Err(e) => {
                self.snapshot.status_text = format!("加载控制端身份失败: {e}");
                self.emit_snapshot();
                return;
            }
        };
        let endpoint = match NnEndpoint::bind(&identity, policy).await {
            Ok(ep) => ep,
            Err(e) => {
                self.snapshot.status_text = format!("绑定本地网络失败: {e}");
                self.emit_snapshot();
                return;
            }
        };
        let label = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "Windows-NNRemote".into());

        match ControllerSession::connect_persisted(
            &endpoint,
            &target,
            label,
            PermissionMask::FULL_CONTROL,
        )
        .await
        {
            Ok(session) => {
                self.active_persisted_target = Some((endpoint.policy().clone(), host_id.to_string()));
                self.attach_controller_session(endpoint, session).await;
            }
            Err(e) => {
                endpoint.close().await;
                self.snapshot.status_text = format!("免票据重连失败: {e}");
                self.emit_snapshot();
            }
        }
    }

    async fn attach_controller_session(
        &mut self,
        endpoint: NnEndpoint,
        mut session: ControllerSession,
    ) {
        let fast_input = session.create_fast_input_sender();
        let _ = session.acquire_input_lease(30_000).await;
        // 同步 Parsec / UU 风格帧率、码率上限与光标模式偏好
        let _ = session
            .set_stream_preferences(StreamPreferences {
                max_fps: self.config.target_fps,
                max_bitrate_mbps: self.config.max_bitrate_mbps,
                show_remote_cursor: self.config.show_remote_cursor,
            })
            .await;

        let mut remote_modes = session
            .get_display_modes(0)
            .await
            .map(to_win_display_modes_view)
            .unwrap_or_default();

        // 若用户选择了「自适应客户端分辨率」或固定预设分辨率，连入瞬间自动切换（并在断连后自动恢复）
        if remote_modes.supported {
            let target_wh = match self.config.resolution_mode {
                WinResolutionMode::KeepHost => None,
                WinResolutionMode::MatchClient => Some(self.driver.local_client_resolution()),
                WinResolutionMode::Preset1080p => Some((1920, 1080)),
                WinResolutionMode::Preset1440p => Some((2560, 1440)),
                WinResolutionMode::Preset4k => Some((3840, 2160)),
            };
            if let Some((tw, th)) = target_wh {
                if let Ok(updated) = session
                    .set_display_mode(
                        0,
                        tw,
                        th,
                        self.config.target_fps,
                        self.config.restore_display_on_disconnect,
                    )
                    .await
                {
                    remote_modes = to_win_display_modes_view(updated);
                }
            }
        }

        let remote_nodes = session.list_windows().await.unwrap_or_default();
        let remote_scale = session
            .get_display_scale(0)
            .await
            .map(|s| WinDisplayScaleView {
                display_index: s.display_index,
                supported: s.supported,
                current_scale_pct: s.current_scale_pct,
                recommended_scale_pct: s.recommended_scale_pct,
                supported_scales_pct: s.supported_scales_pct,
            })
            .unwrap_or_default();
        let initial_badge = format_path_badge(&session.paths());

        let conn = session.conn.clone();
        let session_arc = Arc::new(Mutex::new(session));

        // 后台单向流 + 弱网 FEC Datagram 双路接收循环（共享 VideoReceiverHub 自动幂等去重）
        let rx_driver = Arc::clone(&self.driver);
        let rx_session = Arc::clone(&session_arc);
        let rx_tx = self.event_tx.clone();
        let rx_task = tokio::spawn(async move {
            let hub = Arc::new(Mutex::new(VideoReceiverHub::default()));
            let conn_uni = conn.clone();
            let hub_uni = Arc::clone(&hub);
            let drv_uni = Arc::clone(&rx_driver);
            let sess_uni = Arc::clone(&rx_session);
            let uni_loop = async move {
                while let Ok(mut uni) = conn_uni.accept_uni().await {
                    let h = Arc::clone(&hub_uni);
                    let drv = Arc::clone(&drv_uni);
                    let sess = Arc::clone(&sess_uni);
                    let tx = rx_tx.clone();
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
                                    let accepted = h.lock().await.accept_for_decode(&au);
                                    if accepted && !drv.push_encoded_video_to_window(&au) {
                                        let _ = sess
                                            .lock()
                                            .await
                                            .request_keyframe(au.window_epoch, false)
                                            .await;
                                    }
                                }
                            }
                            StreamKind::Audio => {
                                while let Ok(Some(pkt)) = read_audio_packet(&mut uni).await {
                                    if let Ok(pcm) = pkt.decode_to_pcm() {
                                        drv.play_ctrl_audio(pcm);
                                    }
                                }
                            }
                            StreamKind::Bulk => {
                                let dl_dir = default_downloads_dir();
                                if let Ok(info) = receive_file_stream(&mut uni, &dl_dir).await {
                                    let _ = tx.send(EngineEvent::FileReceived(format!(
                                        "{} ({} KB) -> {}",
                                        info.filename,
                                        info.total_bytes / 1024,
                                        info.saved_path.display()
                                    )));
                                }
                            }
                            StreamKind::Control => {
                                while let Ok(msg) = read_control_msg(&mut uni).await {
                                    match msg {
                                        ControlMsg::ClipboardInline { text_utf8, .. } => {
                                            let _ = tx.send(EngineEvent::CtrlClipboardRemote(text_utf8));
                                        }
                                        ControlMsg::CursorShape(upd) => {
                                            let cur = match upd.shape {
                                                SystemCursorShape::IBeam => CursorKind::IBeam,
                                                SystemCursorShape::Pointer => CursorKind::Pointer,
                                                SystemCursorShape::ResizeEW => CursorKind::ResizeEW,
                                                SystemCursorShape::ResizeNS => CursorKind::ResizeNS,
                                                SystemCursorShape::Crosshair => CursorKind::Crosshair,
                                                _ => CursorKind::Arrow,
                                            };
                                            drv.set_remote_cursor(cur, upd.visible, upd.captured_in_video);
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
                let _ = rx_driver.push_encoded_video_to_window(&au);
            });

            tokio::select! {
                _ = uni_loop => {}
                _ = fec_loop => {}
            }
        });

        // 2 秒心跳：刷新 P2P/Relay 路径与 RTT、续租 30 秒 InputLease，断链即触发自动重连
        let tel_session = Arc::clone(&session_arc);
        let tel_tx = self.event_tx.clone();
        let telemetry_task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(2));
            loop {
                ticker.tick().await;
                let mut guard = tel_session.lock().await;
                if !guard.is_alive() {
                    drop(guard);
                    let _ = tel_tx.send(EngineEvent::ControllerDropped);
                    break;
                }
                let badge = format_path_badge(&guard.paths());
                let lease_ok = guard.acquire_input_lease(30_000).await.is_ok();
                drop(guard);
                if !lease_ok {
                    let _ = tel_tx.send(EngineEvent::ControllerDropped);
                    break;
                }
                let _ = tel_tx.send(EngineEvent::PathBadgeUpdated(badge));
            }
        });

        self.driver
            .set_ctrl_audio_muted(!self.audio_enabled.load(Ordering::Relaxed));
        let clip_tx = self.event_tx.clone();
        self.driver.start_ctrl_clipboard(Arc::new(move |text| {
            let _ = clip_tx.send(EngineEvent::CtrlClipboardLocal(text));
        }));

        self.snapshot.controller_connected = true;
        self.snapshot.reconnecting = false;
        self.snapshot.path_badge = initial_badge;
        self.snapshot.ctrl_nat_diag_code = endpoint.nat_diagnostics(Some(&session_arc.lock().await.paths())).diag_code;
        self.snapshot.remote_windows = to_remote_views(&remote_nodes);
        self.snapshot.remote_display_scale = remote_scale;
        self.snapshot.remote_display_modes = remote_modes;
        self.snapshot.status_text = format!("已连接远端主机（发现 {} 个窗口）", remote_nodes.len());

        self.controller = Some(ActiveController {
            endpoint,
            session: session_arc,
            fast_input,
            rx_task,
            telemetry_task,
            window_geometry_epochs: Arc::new(StdMutex::new(HashMap::new())),
            input_seq: Arc::new(AtomicU64::new(0)),
        });
        self.emit_snapshot();
    }

    async fn handle_unexpected_drop(&mut self) {
        self.driver.stop_ctrl_audio();
        self.driver.stop_ctrl_clipboard();
        if let Some(c) = self.controller.take() {
            c.telemetry_task.abort();
            c.rx_task.abort();
            c.endpoint.close().await;
        }
        self.snapshot.controller_connected = false;
        self.snapshot.path_badge.clear();
        self.snapshot.remote_display_scale = WinDisplayScaleView::default();
        self.snapshot.remote_display_modes = WinDisplayModesView::default();
        if self.auto_reconnect.load(Ordering::Relaxed) && self.active_persisted_target.is_some() {
            self.snapshot.reconnecting = true;
            self.snapshot.status_text = "连接中断，准备自动重连...".into();
            self.emit_snapshot();
            self.schedule_reconnect_attempt(1);
        } else {
            self.snapshot.status_text = "远端连接已断开".into();
            self.emit_snapshot();
        }
    }

    fn schedule_reconnect_attempt(&mut self, attempt: u32) {
        if let Some(h) = self.reconnect_task.take() {
            h.abort();
        }
        let delays = [1u64, 2, 4, 8, 15];
        let delay = delays[(attempt.saturating_sub(1) as usize).min(delays.len() - 1)];
        let tx = self.event_tx.clone();
        self.reconnect_task = Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(delay)).await;
            let _ = tx.send(EngineEvent::ReconnectTick { attempt });
        }));
    }

    async fn try_reconnect_once(&mut self, policy: NetworkPolicy, host_id_str: &str) -> bool {
        let dir = self.ctrl_dir();
        let Ok(host_id) = host_id_str.parse() else {
            return false;
        };
        let store = TrustStore::load_or_default(&dir).unwrap_or_default();
        let Some(rec) = store.get_known_host(&host_id).cloned() else {
            return false;
        };
        let mut target = EndpointAddr::new(host_id);
        for sock in &rec.direct_addrs {
            target = target.with_ip_addr(*sock);
        }
        for url in &rec.relay_urls {
            if let Ok(parsed) = url.parse() {
                target = target.with_relay_url(parsed);
            }
        }
        let Ok(identity) = DeviceIdentity::load_or_create(&dir) else {
            return false;
        };
        let Ok(endpoint) = NnEndpoint::bind(&identity, policy).await else {
            return false;
        };
        let label = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "Windows-NNRemote".into());
        match ControllerSession::connect_persisted(
            &endpoint,
            &target,
            label,
            PermissionMask::FULL_CONTROL,
        )
        .await
        {
            Ok(session) => {
                self.attach_controller_session(endpoint, session).await;
                true
            }
            Err(_) => {
                endpoint.close().await;
                false
            }
        }
    }

    pub async fn send_file_to_remote(&mut self, path_str: &str) {
        let Some(ref c) = self.controller else {
            self.snapshot.status_text = "未连接远端主机，无法发送文件".into();
            self.emit_snapshot();
            return;
        };
        let path = std::path::PathBuf::from(path_str);
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(path_str)
            .to_string();
        let conn = c.session.lock().await.conn.clone();
        match nn_core::send_file_on_connection(&conn, &path, |_, _| {}).await {
            Ok(hdr) => {
                self.snapshot.status_text = format!(
                    "已加密发送文件: {} ({} KB)",
                    hdr.filename,
                    hdr.total_bytes / 1024
                );
            }
            Err(e) => {
                self.snapshot.status_text = format!("发送文件 {name} 失败: {e}");
            }
        }
        self.emit_snapshot();
    }

    pub async fn disconnect_controller(&mut self) {
        if let Some(h) = self.reconnect_task.take() {
            h.abort();
        }
        self.active_persisted_target = None;
        self.snapshot.reconnecting = false;
        self.driver.stop_ctrl_audio();
        self.driver.stop_ctrl_clipboard();
        self.driver.close_all_remote_windows();
        if let Some(c) = self.controller.take() {
            c.telemetry_task.abort();
            c.rx_task.abort();
            c.endpoint.close().await;
        }
        self.snapshot.controller_connected = false;
        self.snapshot.path_badge.clear();
        self.snapshot.remote_windows.clear();
        self.snapshot.remote_display_scale = WinDisplayScaleView::default();
        self.snapshot.remote_display_modes = WinDisplayModesView::default();
        self.snapshot.status_text = "已断开远端连接".into();
        self.emit_snapshot();
    }

    async fn set_remote_display_scale(&mut self, display_index: u32, scale_pct: u32) {
        let Some(ref c) = self.controller else {
            return;
        };
        match c
            .session
            .lock()
            .await
            .set_display_scale(display_index, scale_pct)
            .await
        {
            Ok(info) => {
                self.snapshot.remote_display_scale = WinDisplayScaleView {
                    display_index: info.display_index,
                    supported: info.supported,
                    current_scale_pct: info.current_scale_pct,
                    recommended_scale_pct: info.recommended_scale_pct,
                    supported_scales_pct: info.supported_scales_pct,
                };
                let epochs: Vec<u64> = c
                    .window_geometry_epochs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .keys()
                    .copied()
                    .collect();
                for ep in epochs {
                    let _ = c.session.lock().await.request_keyframe(ep, false).await;
                }
                if let Ok(nodes) = c.session.lock().await.list_windows().await {
                    self.snapshot.remote_windows = to_remote_views(&nodes);
                }
                self.snapshot.status_text =
                    format!("已将远端 Windows 缩放倍率调整为 {}%", info.current_scale_pct);
            }
            Err(e) => {
                self.snapshot.status_text = format!("调整远端缩放失败: {e}");
            }
        }
        self.emit_snapshot();
    }

    async fn set_remote_display_mode(
        &mut self,
        display_index: u32,
        width: u32,
        height: u32,
        refresh_hz: u32,
        restore_on_disconnect: bool,
    ) {
        let Some(ref c) = self.controller else {
            return;
        };
        match c
            .session
            .lock()
            .await
            .set_display_mode(
                display_index,
                width,
                height,
                refresh_hz,
                restore_on_disconnect,
            )
            .await
        {
            Ok(info) => {
                let view = to_win_display_modes_view(info);
                let cur_w = view.current_width;
                let cur_h = view.current_height;
                self.snapshot.remote_display_modes = view;
                if let Ok(scale) = c.session.lock().await.get_display_scale(display_index).await {
                    self.snapshot.remote_display_scale = WinDisplayScaleView {
                        display_index: scale.display_index,
                        supported: scale.supported,
                        current_scale_pct: scale.current_scale_pct,
                        recommended_scale_pct: scale.recommended_scale_pct,
                        supported_scales_pct: scale.supported_scales_pct,
                    };
                }
                let epochs: Vec<u64> = c
                    .window_geometry_epochs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .keys()
                    .copied()
                    .collect();
                for ep in epochs {
                    let _ = c.session.lock().await.request_keyframe(ep, false).await;
                }
                if let Ok(nodes) = c.session.lock().await.list_windows().await {
                    self.snapshot.remote_windows = to_remote_views(&nodes);
                }
                self.snapshot.status_text =
                    format!("已将远端分辨率调整为 {cur_w}×{cur_h}");
            }
            Err(e) => {
                self.snapshot.status_text = format!("调整远端分辨率失败: {e}");
            }
        }
        self.emit_snapshot();
    }

    async fn refresh_remote_windows(&mut self) {
        let Some(ref c) = self.controller else {
            return;
        };
        if let Ok(nodes) = c.session.lock().await.list_windows().await {
            self.snapshot.remote_windows = to_remote_views(&nodes);
            self.snapshot.status_text = format!("已刷新远端窗口列表（{} 个）", nodes.len());
            self.emit_snapshot();
        }
    }

    async fn open_target(&mut self, scope: ShareScope, title: String, width: u32, height: u32) {
        let Some(ref c) = self.controller else {
            return;
        };
        let preferred = if self.driver.probe_hevc_hardware() {
            Some(VideoCodec::Hevc8BitMain)
        } else {
            Some(VideoCodec::H264_8Bit)
        };
        match c.session.lock().await.subscribe_target(scope, preferred).await {
            Ok((window_epoch, geometry_epoch, profile)) => {
                c.window_geometry_epochs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(window_epoch, geometry_epoch);
                let tx = self.event_tx.clone();
                match self.driver.open_remote_window(
                    window_epoch,
                    title,
                    width,
                    height,
                    Arc::new(move |ev| {
                        let _ = tx.send(EngineEvent::RemoteWindow(ev));
                    }),
                ) {
                    Ok(()) => {
                        self.snapshot.status_text = format!(
                            "已打开远端窗口（{:?}，epoch={window_epoch}）",
                            profile.codec
                        );
                    }
                    Err(e) => {
                        let _ = c.session.lock().await.unsubscribe_target(window_epoch).await;
                        self.snapshot.status_text = format!("创建远端窗口失败: {e}");
                    }
                }
                self.emit_snapshot();
            }
            Err(e) => {
                self.snapshot.status_text = format!("订阅远端目标失败: {e}");
                self.emit_snapshot();
            }
        }
    }

    async fn handle_remote_window_event(&mut self, ev: RemoteWindowEvent) {
        let Some(ref c) = self.controller else {
            return;
        };
        match ev {
            RemoteWindowEvent::Input {
                window_epoch,
                event,
            } => {
                let g_epoch = c
                    .window_geometry_epochs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&window_epoch)
                    .copied()
                    .unwrap_or(1);
                let seq = c.input_seq.fetch_add(1, Ordering::Relaxed) + 1;
                let action = match event {
                    RemoteInputPacket::KeyDown { hid } => InputAction::KeyDown { scancode: hid },
                    RemoteInputPacket::KeyUp { hid } => InputAction::KeyUp { scancode: hid },
                    RemoteInputPacket::MouseMove { norm_x, norm_y } => {
                        InputAction::MouseMove { norm_x, norm_y }
                    }
                    RemoteInputPacket::MouseDown {
                        button,
                        norm_x,
                        norm_y,
                    } => InputAction::MouseDown {
                        button,
                        norm_x,
                        norm_y,
                    },
                    RemoteInputPacket::MouseUp {
                        button,
                        norm_x,
                        norm_y,
                    } => InputAction::MouseUp {
                        button,
                        norm_x,
                        norm_y,
                    },
                    RemoteInputPacket::Scroll {
                        delta_x,
                        delta_y,
                        norm_x,
                        norm_y,
                    } => InputAction::Scroll {
                        delta_x,
                        delta_y,
                        norm_x,
                        norm_y,
                    },
                    RemoteInputPacket::ImeCommit { utf8 } => InputAction::ImeCommit { utf8 },
                };
                let _ = c.fast_input.send_fast(window_epoch, g_epoch, seq, action);
            }
            RemoteWindowEvent::Resized {
                window_epoch,
                logical_width,
                logical_height,
            } => {
                self.resize_req_id += 1;
                if let Ok(ack) = c
                    .session
                    .lock()
                    .await
                    .request_resize(self.resize_req_id, window_epoch, logical_width, logical_height)
                    .await
                {
                    c.window_geometry_epochs
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(window_epoch, ack.geometry_epoch);
                }
            }
            RemoteWindowEvent::Closed { window_epoch } => {
                c.window_geometry_epochs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&window_epoch);
                self.driver.close_remote_window(window_epoch);
                if let Err(e) = c.session.lock().await.unsubscribe_target(window_epoch).await {
                    warn!("取消订阅窗口 {window_epoch} 失败: {e}");
                }
            }
            RemoteWindowEvent::FilesDropped { paths, .. } => {
                for p in paths {
                    self.send_file_to_remote(&p).await;
                }
            }
        }
    }
}

fn format_path_badge(paths: &[nn_core::PathSnapshot]) -> String {
    if let Some(sel) = paths.iter().find(|p| p.is_selected).or_else(|| paths.first()) {
        let kind = if sel.is_relay { "Relay 中继" } else { "直连 P2P" };
        format!("{kind} · {:.1} ms · {}", sel.rtt_ms, sel.remote_addr)
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use nn_win_platform::WinInsets;

    #[derive(Default)]
    struct MockDriver {
        received_frames: StdMutex<u64>,
        received_inputs: StdMutex<Vec<String>>,
        host_clipboard: StdMutex<String>,
        ctrl_clipboard: StdMutex<String>,
        active_captures: StdMutex<Vec<u64>>,
    }

    impl PlatformDriver for MockDriver {
        fn probe_hevc_hardware(&self) -> bool {
            false
        }
        fn list_windows(&self) -> Vec<WinWindowInfo> {
            vec![WinWindowInfo {
                hwnd: 1001,
                owner_hwnd: None,
                pid: 4321,
                title: "Notepad".into(),
                rect: WinRect {
                    x: 100,
                    y: 100,
                    width: 800,
                    height: 600,
                },
                insets: WinInsets::default(),
                scale: 1.0,
                minimized: false,
                protected_content: false,
            }]
        }
        fn virtual_desktop_rect(&self) -> WinRect {
            WinRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            }
        }
        fn start_capture(
            &self,
            window_epoch: u64,
            _scope: ShareScope,
            codec: WinCodecKind,
            on_packet: Arc<dyn Fn(EncodedPacket) + Send + Sync>,
        ) {
            self.active_captures.lock().unwrap().push(window_epoch);
            on_packet(EncodedPacket {
                is_idr: true,
                pts_us: 1000,
                codec,
                coded_width: 800,
                coded_height: 608,
                visible_width: 800,
                visible_height: 600,
                annex_b: Bytes::from_static(&[0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1E]),
            });
        }
        fn stop_capture(&self, window_epoch: u64) {
            self.active_captures
                .lock()
                .unwrap()
                .retain(|&w| w != window_epoch);
        }
        fn stop_all_captures(&self) {
            self.active_captures.lock().unwrap().clear();
        }
        fn request_capture_keyframe(&self, _window_epoch: u64) {}
        fn resize_host_window(&self, _hwnd: u64, w: u32, h: u32) -> Option<WinRect> {
            Some(WinRect {
                x: 100,
                y: 100,
                width: w,
                height: h,
            })
        }
        fn inject_host_input(&self, _rect: WinRect, _hwnd: Option<u64>, action: &InputAction) {
            self.received_inputs
                .lock()
                .unwrap()
                .push(format!("{action:?}"));
        }
        fn release_host_keys(&self, _keys: &[WinHwKey]) {}
        fn start_host_clipboard(&self, _on_text: Arc<dyn Fn(String) + Send + Sync>) {}
        fn stop_host_clipboard(&self) {}
        fn apply_host_clipboard(&self, text: &str) {
            *self.host_clipboard.lock().unwrap() = text.to_string();
        }
        fn open_remote_window(
            &self,
            _window_epoch: u64,
            _title: String,
            _w: u32,
            _h: u32,
            _on_event: Arc<dyn Fn(RemoteWindowEvent) + Send + Sync>,
        ) -> Result<(), String> {
            Ok(())
        }
        fn push_encoded_video_to_window(&self, _au: &EncodedAccessUnit) -> bool {
            *self.received_frames.lock().unwrap() += 1;
            true
        }
        fn set_remote_cursor(&self, _cursor: CursorKind, _visible: bool, _in_video: bool) {}
        fn close_remote_window(&self, _window_epoch: u64) {}
        fn close_all_remote_windows(&self) {}
        fn start_ctrl_clipboard(&self, _on_text: Arc<dyn Fn(String) + Send + Sync>) {}
        fn stop_ctrl_clipboard(&self) {}
        fn apply_ctrl_clipboard(&self, text: &str) {
            *self.ctrl_clipboard.lock().unwrap() = text.to_string();
        }
    }

    #[tokio::test]
    async fn win_app_engine_full_loopback_lifecycle() {
        let tmp = std::env::temp_dir().join(format!("nn-win-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let driver = Arc::new(MockDriver::default());
        let last_snap = Arc::new(StdMutex::new(UiSnapshot::default()));
        let snap_ref = Arc::clone(&last_snap);

        let (mut engine, _tx, _rx) = AppEngine::new(
            tmp.clone(),
            Arc::clone(&driver),
            Arc::new(move |s| {
                *snap_ref.lock().unwrap() = s;
            }),
        );
        assert_eq!(engine.initial_snapshot().status_text, "就绪");

        // 1. 启动 Host（Loopback）
        engine
            .start_host_with_policy_and_port(NetworkPolicy::LoopbackOnly, 0, false)
            .await;
        let ticket = last_snap.lock().unwrap().current_ticket.clone();
        let host_id = last_snap.lock().unwrap().host_endpoint_id.clone();
        assert!(ticket.starts_with("nnr1:"));

        // 2. 一次性票据连接 + 获取窗口列表
        engine
            .connect_with_ticket(NetworkPolicy::LoopbackOnly, &ticket)
            .await;
        assert!(last_snap.lock().unwrap().controller_connected);
        assert_eq!(last_snap.lock().unwrap().remote_windows.len(), 1);

        // 3. 打开独立远端窗口 -> 收到 IDR 视频帧
        engine
            .handle_event(EngineEvent::Ui(UiCommand::OpenRemoteWindow {
                window_id: 1001,
                title: "Notepad".into(),
                width: 800,
                height: 600,
            }))
            .await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(*driver.received_frames.lock().unwrap() >= 1);

        // 4. 键鼠输入 + 双向剪贴板
        engine
            .handle_event(EngineEvent::RemoteWindow(RemoteWindowEvent::Input {
                window_epoch: 1001,
                event: RemoteInputPacket::KeyDown { hid: 0x04 }, // USB HID 'A'
            }))
            .await;
        engine
            .handle_event(EngineEvent::CtrlClipboardLocal("from-ctrl".into()))
            .await;
        engine
            .handle_event(EngineEvent::HostClipboardLocal("from-host".into()))
            .await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!driver.received_inputs.lock().unwrap().is_empty());
        assert_eq!(driver.host_clipboard.lock().unwrap().as_str(), "from-ctrl");

        // 5. 关闭远端窗口 -> Unsubscribe 释放采集器
        engine
            .handle_event(EngineEvent::RemoteWindow(RemoteWindowEvent::Closed {
                window_epoch: 1001,
            }))
            .await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(driver.active_captures.lock().unwrap().is_empty());

        // 6. 断开后免票据一键重连（PersistedTrust）
        engine.disconnect_controller().await;
        engine
            .connect_persisted(NetworkPolicy::LoopbackOnly, &host_id)
            .await;
        assert!(last_snap.lock().unwrap().controller_connected);

        // 7. 优雅关闭
        assert!(!engine.handle_event(EngineEvent::Ui(UiCommand::Shutdown)).await);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
