//! 跨平台可测的 Windows 应用核心状态机引擎（直连 `nn-core`，零 C-ABI 开销）：
//! - 在 Windows 上由 `WinPlatformDriver` 驱动真实 WGC/DXGI 采集、Media Foundation 硬编硬解、
//!   D3D11 独立任务栏窗口、`SendInput` 与隐私剪贴板；
//! - 在 macOS/Linux 上也可通过内存驱动完整跑通端到端 QUIC 单元测试，确保业务编排零回归。

#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
mod capture_gate;
use capture_gate::CaptureGate;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use iroh::EndpointAddr;
use nn_core::audio::{read_audio_packet, AudioPacket};
use nn_core::file_transfer::{default_downloads_dir, receive_file_stream, ReceivedFileInfo};
use nn_core::media::{EncodedAccessUnit, VideoCodec};
use nn_core::proto::{
    read_control_msg, read_stream_kind, CodecCapabilities, ControlMsg, InputAction, StreamKind,
};
use nn_core::{
    handle_host_connection, keymap, parse_release_json_for_platform, parse_sha256sums_for_file,
    update_check_urls_with_custom, verify_file_sha256, ControllerSession, DeviceIdentity,
    DisplayMode, DisplayModesInfo, DisplayScaleInfo, FastInputSender, HostHooks, HostState,
    LogicalRect, NetworkPolicy, NnEndpoint, NnError, PairingTicket, PermissionMask, ShareScope,
    StreamPreferences, SystemCursorShape, TrustStore, UpdateCheckResult, WindowNode,
};
use nn_win_platform::{
    AuthorizedControllerView, CursorKind, EncodedPacket, KnownHostView, RemoteInputPacket,
    RemoteWindowEvent, RemoteWindowView, UiCommand, UiSnapshot, WinActiveSessionView, WinAppConfig,
    WinControllerStatsView, WinDisplayMode, WinDisplayModesView, WinDisplayScaleView, WinHwKey,
    WinPolicyKind, WinRect, WinResolutionMode, WinStatsOverlayMode, WinUpdateStatusView,
    WinViewScaleMode, WinWindowInfo,
};
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;
use tracing::{info, warn};

/// 平台能力抽象（Windows 真机由 `WinPlatformDriver` 实现，单测可注入内存模拟实现）。
pub trait PlatformDriver: Send + Sync + 'static {
    fn probe_hevc_hardware(&self) -> bool;
    fn probe_hevc_hardware_encoder(&self) -> bool {
        self.probe_hevc_hardware()
    }
    fn probe_hevc_main10_hdr_encoder(&self) -> Option<u32> {
        None
    }
    fn probe_hevc_8bit_444_encoder(&self) -> Option<u32> {
        None
    }
    fn probe_hevc_10bit_444_hdr_encoder(&self) -> Option<u32> {
        None
    }
    fn query_target_display_state(&self, _scope: &ShareScope) -> nn_core::TargetDisplayState {
        nn_core::TargetDisplayState::default()
    }
    fn capture_fps_limit(&self) -> u32 {
        60
    }
    fn list_windows(&self) -> Vec<WinWindowInfo>;
    fn start_capture(
        &self,
        spec: &nn_core::CaptureSpec,
        on_packet: Arc<dyn Fn(EncodedPacket) + Send + Sync>,
        on_lost: Arc<dyn Fn(u64) + Send + Sync>,
    ) -> Result<(), String>;
    fn valid_capture_window(&self, hwnd: u64, pid: u32) -> bool {
        self.list_windows()
            .iter()
            .any(|w| w.hwnd == hwnd && w.pid == pid && !w.protected_content && !w.minimized)
    }
    fn stop_capture(&self, window_epoch: u64);
    fn stop_all_captures(&self);
    fn request_capture_keyframe(&self, window_epoch: u64);
    fn set_host_bitrate(&self, _target: u64, _bitrate_bps: u32) {}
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
    fn local_client_resolution(&self) -> (u32, u32) {
        (1920, 1080)
    }
    fn set_remote_view_scale_mode(&self, _mode: WinViewScaleMode) {}
    fn set_remote_stats_hud(&self, _suffix: &str) {}
    fn http_get_text(&self, _url: &str) -> Result<String, String> {
        Err("当前驱动未实现 HTTPS 获取".into())
    }
    fn http_download_file(
        &self,
        _url: &str,
        _dest: &Path,
        _on_progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
    ) -> Result<u64, String> {
        Err("当前驱动未实现 HTTPS 下载".into())
    }
    fn launch_installer(&self, _path: &Path) {}
    fn open_url(&self, _url: &str) {}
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

#[derive(Clone)]
struct HostTargetRecord {
    gate: Arc<CaptureGate>,
    pid: Option<u32>,
    hwnd: Option<u64>,
    rect: WinRect,
}

struct ActiveHost {
    endpoint: NnEndpoint,
    state: Arc<Mutex<HostState>>,
    accept_task: JoinHandle<()>,
    monitor_task: JoinHandle<()>,
    targets: Arc<StdMutex<HashMap<u64, HostTargetRecord>>>,
}

#[derive(Debug)]
struct VideoRxMetrics {
    frames_in_window: u32,
    bytes_in_window: u64,
    window_start: Instant,
    last_fps: f32,
    last_video_bps: u64,
    last_width: u16,
    last_height: u16,
    last_codec: &'static str,
}

impl Default for VideoRxMetrics {
    fn default() -> Self {
        Self {
            frames_in_window: 0,
            bytes_in_window: 0,
            window_start: Instant::now(),
            last_fps: 0.0,
            last_video_bps: 0,
            last_width: 0,
            last_height: 0,
            last_codec: "H.264",
        }
    }
}

impl VideoRxMetrics {
    fn record(&mut self, au: &EncodedAccessUnit) {
        self.frames_in_window += 1;
        self.bytes_in_window = self.bytes_in_window.saturating_add(au.payload.len() as u64);
        if au.visible_width > 0 {
            self.last_width = au.visible_width;
        }
        if au.visible_height > 0 {
            self.last_height = au.visible_height;
        }
        self.last_codec = match au.codec {
            VideoCodec::H264_8Bit => "H.264",
            VideoCodec::Hevc8BitMain => "HEVC",
            VideoCodec::Hevc10BitMain10 => "HEVC 10b",
            VideoCodec::Hevc8Bit444 => "HEVC 4:4:4",
            VideoCodec::Hevc10Bit444 => "HEVC 10b 4:4:4",
        };
    }

    fn sample(&mut self) -> (f32, u64, u16, u16, String) {
        let elapsed = self.window_start.elapsed().as_secs_f64();
        if elapsed >= 0.45 {
            self.last_fps = (self.frames_in_window as f64 / elapsed) as f32;
            self.last_video_bps = ((self.bytes_in_window as f64) * 8.0 / elapsed) as u64;
            self.frames_in_window = 0;
            self.bytes_in_window = 0;
            self.window_start = Instant::now();
        }
        (
            self.last_fps,
            self.last_video_bps,
            self.last_width,
            self.last_height,
            self.last_codec.to_string(),
        )
    }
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
    preference_revision: u64,
}

pub enum EngineEvent {
    Ui(UiCommand),
    RemoteWindow(RemoteWindowEvent),
    HostClipboardLocal(String),
    CtrlClipboardLocal(String),
    CtrlClipboardRemote(String),
    FileReceived(String),
    ControllerDropped,
    ReconnectTick {
        attempt: u32,
    },
    ApplyPreferences(u64),
    ControllerTelemetryUpdated {
        badge: String,
        stats: WinControllerStatsView,
    },
    HostActiveSessionsUpdated(Vec<WinActiveSessionView>),
    UpdateCheckFinished {
        user_initiated: bool,
        result: Option<UpdateCheckResult>,
    },
    UpdateDownloadProgress(u8),
    UpdateDownloadFinished {
        result: Result<(PathBuf, bool), String>,
    },
    RefreshHostAcl,
}

struct EngineHostHooks<D: PlatformDriver> {
    driver: Arc<D>,
    video_tx: nn_core::VideoPublisher,
    targets: Arc<StdMutex<HashMap<u64, HostTargetRecord>>>,
    clipboard_enabled: Arc<AtomicBool>,
    event_tx: mpsc::UnboundedSender<EngineEvent>,
}

impl<D: PlatformDriver> HostHooks for EngineHostHooks<D> {
    fn verifies_video_profile(&self) -> bool {
        true
    }

    fn query_target_display_state(&self, scope: ShareScope) -> nn_core::TargetDisplayState {
        self.driver.query_target_display_state(&scope)
    }

    fn prepare_capture(&self, spec: &nn_core::CaptureSpec) -> nn_core::Result<()> {
        let (hwnd, pid, rect) = match spec.scope {
            ShareScope::SingleWindow { window_id } => {
                let w = self
                    .driver
                    .list_windows()
                    .into_iter()
                    .find(|w| {
                        w.hwnd == window_id
                            && spec.instance.is_some_and(|(pid, _)| pid == w.pid)
                            && !w.minimized
                            && !w.protected_content
                    })
                    .ok_or_else(|| NnError::Unauthorized("窗口不可用或已由其他应用占用".into()))?;
                (Some(w.hwnd), Some(w.pid), w.rect)
            }
            ShareScope::Display { display_id: 0 } => {
                let (width, height) = self.driver.local_client_resolution();
                (
                    None,
                    None,
                    WinRect {
                        x: 0,
                        y: 0,
                        width,
                        height,
                    },
                )
            }
            _ => return Err(NnError::Unauthorized("无法精确采集此目标".into())),
        };
        let gate = CaptureGate::new(spec, self.video_tx.clone());
        let producer = gate.clone();
        let invalidate = gate.clone();
        self.targets.lock().unwrap().insert(
            spec.id,
            HostTargetRecord {
                hwnd,
                pid,
                rect,
                gate: gate.clone(),
            },
        );
        self.driver
            .start_capture(
                spec,
                Arc::new(move |pkt| producer.packet(pkt)),
                Arc::new(move |generation| invalidate.invalidate(generation)),
            )
            .map_err(NnError::Transport)?;
        if !gate.wait_ready(Duration::from_millis(3000)) {
            return Err(NnError::Transport("采集器未能在时限内产生完整首帧".into()));
        }
        Ok(())
    }

    fn commit_prepared(
        &self,
        specs: &[nn_core::CaptureSpec],
        commit: &mut dyn FnMut() -> nn_core::Result<()>,
    ) -> nn_core::Result<()> {
        let gates = {
            let records = self.targets.lock().unwrap();
            specs
                .iter()
                .map(|spec| {
                    records
                        .get(&spec.id)
                        .map(|r| r.gate.clone())
                        .ok_or_else(|| NnError::Transport("采集目标已关闭".into()))
                })
                .collect::<nn_core::Result<Vec<_>>>()?
        };
        CaptureGate::commit_all(&gates, commit)
    }

    fn activate_capture(&self, _spec: &nn_core::CaptureSpec) {
        let _ = self.event_tx.send(EngineEvent::RefreshHostAcl);
    }

    fn cancel_prepared_capture(&self, id: u64) {
        self.on_unsubscribe(id);
    }

    fn on_unsubscribe(&self, window_epoch: u64) {
        let rec = self.targets.lock().unwrap().remove(&window_epoch);
        if let Some(rec) = rec {
            rec.gate.close();
        }
        self.driver.stop_capture(window_epoch);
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
        let Some(rec) = self.targets.lock().unwrap().get(&window_epoch).cloned() else {
            return;
        };
        if let (Some(hwnd), Some(pid)) = (rec.hwnd, rec.pid) {
            if !self.driver.valid_capture_window(hwnd, pid) {
                return;
            }
        }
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

    fn on_target_bitrate(&self, id: u64, bitrate_bps: u32, _fec_redundancy_pct: u8) {
        self.driver.set_host_bitrate(id, bitrate_bps);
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

    fn on_session_connected(&self, _session: &nn_core::ActiveSessionInfo) {
        let _ = self.event_tx.send(EngineEvent::RefreshHostAcl);
    }

    fn on_session_disconnected(&self) {
        self.driver.restore_host_displays();
        let _ = self.event_tx.send(EngineEvent::RefreshHostAcl);
    }
}

pub fn build_network_policy(kind: WinPolicyKind, relay_url: &str) -> NetworkPolicy {
    match kind {
        WinPolicyKind::Auto => NetworkPolicy::Auto,
        WinPolicyKind::PublicP2P => NetworkPolicy::PublicP2P,
        WinPolicyKind::LanOnly => NetworkPolicy::LanOnly,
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
                policy: Some(cfg.policy),
                relay_url: cfg.relay_url.clone(),
                clipboard_sync: cfg.clipboard_sync,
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
                stats_overlay_mode: cfg.stats_overlay_mode,
                stats_overlay_position: cfg.stats_overlay_position,
                stats_overlay_opacity_pct: cfg.stats_overlay_opacity_pct,
                auto_check_updates: cfg.auto_check_updates,
                update_frequency: cfg.update_frequency,
                auto_download_updates: cfg.auto_download_updates,
                custom_update_mirror: cfg.custom_update_mirror.clone(),
                skipped_update_version: cfg.skipped_update_version.clone(),
                status_text: "就绪".into(),
                ..Default::default()
            },
            config: cfg,
            resize_req_id: 0,
            preference_revision: 0,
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
            let mut guard = h.state.lock().await;
            self.snapshot.authorized_controllers = guard
                .trust
                .authorized_controllers()
                .map(|c| AuthorizedControllerView {
                    controller_id: c.controller_id.clone(),
                    label: c.label.clone(),
                    revoked: c.revoked,
                })
                .collect();
            self.snapshot.active_host_sessions = guard
                .active_sessions_snapshot()
                .into_iter()
                .map(to_win_active_session_view)
                .collect();
        } else {
            self.snapshot.authorized_controllers.clear();
            self.snapshot.active_host_sessions.clear();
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
                UiCommand::SwitchPolicy { policy, relay_url } => {
                    self.config.policy = policy;
                    self.config.relay_url = relay_url.clone();
                    self.config.save(&self.data_root);
                    self.snapshot.policy = Some(policy);
                    self.snapshot.relay_url = relay_url.clone();
                    if self.controller.is_some() {
                        if let Some((_, host_id)) = self.active_persisted_target.clone() {
                            let np = build_network_policy(policy, &relay_url);
                            self.snapshot.status_text = format!("正在切换连接方式（{}）...", np.name());
                            self.emit_snapshot();
                            self.connect_persisted(np, &host_id).await;
                            return true;
                        }
                    }
                    self.emit_snapshot();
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
                    prefer_444,
                    prefer_hdr,
                } => {
                    self.config.resolution_mode = resolution_mode;
                    self.config.restore_display_on_disconnect = restore_on_disconnect;
                    self.config.view_scale_mode = view_scale_mode;
                    self.config.target_fps = target_fps;
                    self.config.max_bitrate_mbps = max_bitrate_mbps;
                    self.config.show_remote_cursor = show_remote_cursor;
                    self.config.prefer_444 = prefer_444;
                    self.config.prefer_hdr = prefer_hdr;
                    self.config.save(&self.data_root);
                    self.snapshot.resolution_mode = resolution_mode;
                    self.snapshot.restore_display_on_disconnect = restore_on_disconnect;
                    self.snapshot.view_scale_mode = view_scale_mode;
                    self.snapshot.target_fps = target_fps;
                    self.snapshot.max_bitrate_mbps = max_bitrate_mbps;
                    self.snapshot.show_remote_cursor = show_remote_cursor;
                    self.snapshot.prefer_444 = prefer_444;
                    self.snapshot.prefer_hdr = prefer_hdr;
                    self.driver.set_remote_view_scale_mode(view_scale_mode);
                    if self.controller.is_some() {
                        self.preference_revision = self.preference_revision.wrapping_add(1);
                        let revision = self.preference_revision;
                        let tx = self.event_tx.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(150)).await;
                            let _ = tx.send(EngineEvent::ApplyPreferences(revision));
                        });
                    }
                    self.emit_snapshot();
                }
                UiCommand::DisconnectHostSession { session_id } => {
                    self.disconnect_host_session(session_id).await;
                }
                UiCommand::SetStatsOverlayPrefs {
                    mode,
                    position,
                    opacity_pct,
                } => {
                    self.config.stats_overlay_mode = mode;
                    self.config.stats_overlay_position = position;
                    self.config.stats_overlay_opacity_pct = opacity_pct.clamp(35, 95);
                    self.config.save(&self.data_root);
                    self.snapshot.stats_overlay_mode = mode;
                    self.snapshot.stats_overlay_position = position;
                    self.snapshot.stats_overlay_opacity_pct = self.config.stats_overlay_opacity_pct;
                    self.push_hud_to_open_windows();
                    self.emit_snapshot();
                }
                UiCommand::SetAutoUpdatePrefs {
                    auto_check,
                    frequency,
                    auto_download,
                    custom_mirror,
                } => {
                    self.config.auto_check_updates = auto_check;
                    self.config.update_frequency = frequency;
                    self.config.auto_download_updates = auto_download;
                    self.config.custom_update_mirror = custom_mirror.trim().to_string();
                    self.config.save(&self.data_root);
                    self.snapshot.auto_check_updates = auto_check;
                    self.snapshot.update_frequency = frequency;
                    self.snapshot.auto_download_updates = auto_download;
                    self.snapshot.custom_update_mirror = self.config.custom_update_mirror.clone();
                    self.emit_snapshot();
                }
                UiCommand::CheckUpdates { user_initiated } => {
                    self.spawn_update_check(user_initiated);
                }
                UiCommand::DownloadAndInstallUpdate => {
                    self.spawn_update_download_and_install();
                }
                UiCommand::SkipUpdateVersion { version } => {
                    self.config.skipped_update_version = version.clone();
                    self.config.save(&self.data_root);
                    self.snapshot.skipped_update_version = version;
                    self.snapshot.update_status.update_available = false;
                    self.emit_snapshot();
                }
                UiCommand::Shutdown => {
                    self.disconnect_controller().await;
                    self.stop_host().await;
                    nn_core::video_trace::flush();
                    return false;
                }
            },
            EngineEvent::ApplyPreferences(revision) => {
                if let Some(c) = self
                    .controller
                    .as_ref()
                    .filter(|_| revision == self.preference_revision)
                {
                    let prefs = self.stream_preferences();
                    let mut session = c.session.lock().await;
                    let result = if session.granted_permissions.contains(PermissionMask::INPUT) {
                        session.set_stream_preferences(prefs).await
                    } else {
                        Err(NnError::LeaseRejected("只读连接不能更改画质".into()))
                    };
                    self.snapshot.status_text = match result {
                        Ok(_) if !session.verifies_video_profile => {
                            "已发送画质偏好，旧版主机未确认生效值".into()
                        }
                        Ok(applied) if c.window_geometry_epochs.lock().unwrap().is_empty() => {
                            format!("后续订阅帧率上限为 {} fps", applied.max_fps)
                        }
                        Ok(applied) => format!("当前帧率上限为 {} fps", applied.max_fps),
                        Err(e) => format!("保留原画质设置。{e}"),
                    };
                    drop(session);
                    self.emit_snapshot();
                }
            }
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
            EngineEvent::ControllerTelemetryUpdated { badge, stats } => {
                self.snapshot.path_badge = badge;
                self.snapshot.controller_stats = stats;
                if let Some(ref c) = self.controller {
                    let paths = c.session.lock().await.paths();
                    let diag = c.endpoint.nat_diagnostics(Some(&paths));
                    self.snapshot.ctrl_nat_diag_code = diag.diag_code;
                    self.snapshot.channel_summary =
                        format_channel_summary(&paths, c.endpoint.policy());
                }
                self.push_hud_to_open_windows();
                self.emit_snapshot();
            }
            EngineEvent::HostActiveSessionsUpdated(sessions) => {
                if !self.snapshot.host_running {
                    return true;
                }
                if self.snapshot.ticket_expires_at <= unix_now_secs() {
                    self.snapshot.current_ticket.clear();
                }
                self.snapshot.active_host_sessions = sessions;
                self.emit_snapshot();
            }
            EngineEvent::UpdateCheckFinished {
                user_initiated,
                result,
            } => {
                self.handle_update_check_finished(user_initiated, result);
            }
            EngineEvent::UpdateDownloadProgress(pct) => {
                self.snapshot.update_status.downloading = true;
                self.snapshot.update_status.download_progress_pct = pct;
                self.snapshot.update_status.status_message = format!("下载更新中… {pct}%");
                self.emit_snapshot();
            }
            EngineEvent::UpdateDownloadFinished { result } => {
                self.handle_update_download_finished(result);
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
        // Progress is transient. Every exit publishes the engine's regular snapshot.
        (self.on_snapshot)(UiSnapshot {
            host_starting: true,
            ..self.snapshot.clone()
        });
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
        let endpoint = match NnEndpoint::bind_host(&identity, policy, udp_port).await {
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

        let hevc_ok = self.driver.probe_hevc_hardware_encoder();
        let hdr10_max_fps = self.driver.probe_hevc_main10_hdr_encoder();
        let hevc8_444_fps = self.driver.probe_hevc_8bit_444_encoder();
        let hevc10_444_fps = self.driver.probe_hevc_10bit_444_hdr_encoder();
        let max_fps_444 = match (hevc8_444_fps, hevc10_444_fps) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => 0,
        };
        let host_windows = self.driver.list_windows();
        let targets = Arc::new(StdMutex::new(HashMap::new()));

        let mut host_state = HostState::new(endpoint.id(), trust);
        host_state.trust_save_dir = Some(dir.clone());
        host_state.host_capabilities = CodecCapabilities {
            h264_8bit: true,
            hevc_8bit_main: hevc_ok,
            hevc_10bit_main10: hdr10_max_fps.is_some(),
            hevc_8bit_444: hevc8_444_fps.is_some(),
            hevc_10bit_444: hevc10_444_fps.is_some(),
            hdr10_pq: hdr10_max_fps.is_some() || hevc10_444_fps.is_some(),
            max_width: 3840,
            max_height: 2160,
            max_fps: self.driver.capture_fps_limit(),
            max_bitrate_mbps: 500,
            max_fps_444,
            max_fps_hdr10: hdr10_max_fps.unwrap_or(0),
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
        });
        state.lock().await.hooks = Some(hooks);

        let perms = if read_only {
            PermissionMask::READ_ONLY
        } else {
            PermissionMask::FULL_CONTROL
        };
        let (ticket_str, ticket_expires_at) = match endpoint.issue_ticket(300, perms) {
            Ok(ticket) => {
                let encoded = ticket.encode().unwrap_or_default();
                let expiry = ticket.expires_at_unix_s;
                state.lock().await.tickets.register(ticket);
                (encoded, expiry)
            }
            Err(_) => (String::new(), 0),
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

        let st_mon = Arc::clone(&state);
        let mon_tx = self.event_tx.clone();
        let mon_targets = Arc::clone(&targets);
        let catalog_driver = self.driver.clone();
        let monitor_task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(1));
            let mut last_hdr_by_scope: HashMap<ShareScope, nn_core::TargetDisplayState> =
                HashMap::new();
            loop {
                ticker.tick().await;
                let active = st_mon.lock().await.has_active_sessions();
                if active {
                    let active_scopes: Vec<ShareScope> = {
                        let guard = mon_targets.lock().unwrap();
                        let mut scopes = vec![ShareScope::Display { display_id: 0 }];
                        for rec in guard.values() {
                            if let Some(hwnd) = rec.hwnd {
                                let sc = ShareScope::SingleWindow { window_id: hwnd };
                                if !scopes.contains(&sc) {
                                    scopes.push(sc);
                                }
                            }
                        }
                        scopes
                    };
                    let driver = catalog_driver.clone();
                    if let Ok((nodes, hdr_states)) = tokio::task::spawn_blocking(move || {
                        let nodes = to_window_nodes(&driver.list_windows());
                        let states: Vec<(ShareScope, nn_core::TargetDisplayState)> = active_scopes
                            .into_iter()
                            .map(|sc| {
                                let st = driver.query_target_display_state(&sc);
                                (sc, st)
                            })
                            .collect();
                        (nodes, states)
                    })
                    .await
                    {
                        st_mon.lock().await.update_windows(nodes);
                        for (scope, next_state) in hdr_states {
                            let prev = last_hdr_by_scope.insert(scope, next_state);
                            if prev.is_some_and(|p| p != next_state) {
                                nn_core::notify_display_color_change(&st_mon, scope, next_state)
                                    .await;
                            }
                        }
                    }
                } else {
                    last_hdr_by_scope.clear();
                }
                let sessions: Vec<WinActiveSessionView> = st_mon
                    .lock()
                    .await
                    .active_sessions_snapshot()
                    .into_iter()
                    .map(to_win_active_session_view)
                    .collect();
                let _ = mon_tx.send(EngineEvent::HostActiveSessionsUpdated(sessions));
            }
        });

        self.snapshot.host_running = true;
        self.snapshot.host_endpoint_id = endpoint.id().to_string();
        self.snapshot.current_ticket = ticket_str;
        self.snapshot.ticket_expires_at = ticket_expires_at;
        self.snapshot.status_text.clear();

        self.host = Some(ActiveHost {
            endpoint,
            state,
            accept_task,
            monitor_task,
            targets,
        });
        self.reload_authorized_controllers().await;
        self.emit_snapshot();
        info!("Windows Host 启动完成");
    }

    pub async fn stop_host(&mut self) {
        self.driver.stop_host_audio();
        self.driver.stop_host_clipboard();
        self.driver.restore_host_displays();
        if let Some(h) = self.host.take() {
            h.monitor_task.abort();
            h.accept_task.abort();
            for (_, rec) in h.targets.lock().unwrap().drain() {
                rec.gate.close();
            }
            self.driver.stop_all_captures();
            h.endpoint.close().await;
        }
        self.snapshot.host_running = false;
        self.snapshot.current_ticket.clear();
        self.snapshot.ticket_expires_at = 0;
        self.snapshot.authorized_controllers.clear();
        self.snapshot.active_host_sessions.clear();
        self.snapshot.status_text.clear();
        self.emit_snapshot();
    }

    async fn disconnect_host_session(&mut self, session_id: u64) {
        let Some(ref h) = self.host else {
            return;
        };
        let kicked = {
            let mut guard = h.state.lock().await;
            let ok = guard.disconnect_session(session_id);
            self.snapshot.active_host_sessions = guard
                .active_sessions_snapshot()
                .into_iter()
                .map(to_win_active_session_view)
                .collect();
            ok
        };
        if kicked {
            self.snapshot.status_text = "已断开远端连入会话".into();
            self.emit_snapshot();
        }
    }

    fn push_hud_to_open_windows(&self) {
        let suffix = format_stats_hud_suffix(
            self.config.stats_overlay_mode,
            &self.snapshot.controller_stats,
        );
        self.driver.set_remote_stats_hud(&suffix);
    }

    fn spawn_update_check(&mut self, user_initiated: bool) {
        if self.snapshot.update_status.checking || self.snapshot.update_status.downloading {
            return;
        }
        if !user_initiated {
            if !self.config.auto_check_updates {
                return;
            }
            let Some(iv) = self.config.update_frequency.interval_secs() else {
                return;
            };
            let now = unix_now_secs();
            if iv > 0 && now.saturating_sub(self.config.last_update_check_unix_s) < iv {
                return;
            }
        }
        self.snapshot.update_status.checking = true;
        self.snapshot.update_status.status_message = "正在检查更新…".into();
        self.emit_snapshot();

        let driver = Arc::clone(&self.driver);
        let tx = self.event_tx.clone();
        let mirror = self.config.custom_update_mirror.trim().to_string();
        let mirror_opt = if mirror.is_empty() { None } else { Some(mirror) };
        let urls = update_check_urls_with_custom(mirror_opt.as_deref());
        let cur_ver = env!("CARGO_PKG_VERSION").to_string();

        tokio::task::spawn_blocking(move || {
            let mut parsed = None;
            for url in urls {
                if let Ok(body) = driver.http_get_text(&url) {
                    if let Some(info) = parse_release_json_for_platform(
                        &cur_ver,
                        &body,
                        "windows-x64-setup",
                        mirror_opt.as_deref(),
                    ) {
                        parsed = Some(info);
                        break;
                    }
                }
            }
            let _ = tx.send(EngineEvent::UpdateCheckFinished {
                user_initiated,
                result: parsed,
            });
        });
    }

    fn handle_update_check_finished(
        &mut self,
        user_initiated: bool,
        result: Option<UpdateCheckResult>,
    ) {
        self.snapshot.update_status.checking = false;
        let Some(info) = result else {
            if user_initiated {
                self.snapshot.update_status.status_message = "检查更新失败".into();
                self.snapshot.status_text = "检查更新失败，请检查网络或镜像源设置".into();
            } else {
                self.snapshot.update_status.status_message.clear();
            }
            self.emit_snapshot();
            return;
        };

        self.config.last_update_check_unix_s = unix_now_secs();
        self.config.save(&self.data_root);

        if !info.update_available {
            self.snapshot.update_status = WinUpdateStatusView {
                status_message: format!("已是最新版本 (v{})", info.current_version),
                ..Default::default()
            };
            if user_initiated {
                self.snapshot.status_text = self.snapshot.update_status.status_message.clone();
            }
            self.emit_snapshot();
            return;
        }

        if !user_initiated && self.config.skipped_update_version == info.latest_version {
            self.snapshot.update_status.status_message.clear();
            self.emit_snapshot();
            return;
        }

        self.snapshot.update_status = WinUpdateStatusView {
            checking: false,
            update_available: true,
            latest_version: info.latest_version.clone(),
            release_notes: info.release_notes,
            html_url: info.html_url,
            download_url: info.download_url.unwrap_or_default(),
            download_filename: info
                .download_filename
                .unwrap_or_else(|| format!("NNRemote-v{}-windows-x64-setup.exe", info.latest_version)),
            download_size: info.download_size.unwrap_or(0),
            sha256: info.sha256,
            sha256sums_url: info.sha256sums_url,
            downloading: false,
            download_progress_pct: 0,
            verifying: false,
            verified_local_path: None,
            sha256_verified: false,
            status_message: format!("发现新版本 v{}", info.latest_version),
        };
        self.snapshot.status_text = format!("发现新版本 v{}，可点击顶部按钮一键下载校验安装", info.latest_version);
        self.emit_snapshot();

        if self.config.auto_download_updates && !self.snapshot.update_status.download_url.is_empty() {
            self.spawn_update_download_and_install();
        }
    }

    fn spawn_update_download_and_install(&mut self) {
        let upd = self.snapshot.update_status.clone();
        if !upd.update_available || upd.downloading || upd.verifying {
            return;
        }
        if upd.download_url.is_empty() {
            if !upd.html_url.is_empty() {
                self.driver.open_url(&upd.html_url);
            }
            return;
        }
        self.snapshot.update_status.downloading = true;
        self.snapshot.update_status.download_progress_pct = 0;
        self.snapshot.update_status.status_message = "正在下载更新…".into();
        self.emit_snapshot();

        let driver = Arc::clone(&self.driver);
        let tx = self.event_tx.clone();
        let dest = default_downloads_dir()
            .join("Updates")
            .join(&upd.download_filename);
        let expected_size = upd.download_size;

        tokio::task::spawn_blocking(move || {
            let last_pct = Arc::new(AtomicU64::new(0));
            let tx_prog = tx.clone();
            let lp = Arc::clone(&last_pct);
            let dl_res = driver.http_download_file(
                &upd.download_url,
                &dest,
                Arc::new(move |done, total| {
                    let denom = if total > 0 { total } else { expected_size };
                    if let Some(raw_pct) = done.saturating_mul(100).checked_div(denom) {
                        let pct = raw_pct.min(100);
                        let prev = lp.swap(pct, Ordering::AcqRel);
                        if pct != prev {
                            let _ = tx_prog.send(EngineEvent::UpdateDownloadProgress(pct as u8));
                        }
                    }
                }),
            );
            let outcome = match dl_res {
                Err(e) => Err(format!("下载失败: {e}")),
                Ok(_) => {
                    let mut expected_sha = upd.sha256.clone();
                    if expected_sha.is_none() {
                        if let Some(ref sums_url) = upd.sha256sums_url {
                            if let Ok(sums_txt) = driver.http_get_text(sums_url) {
                                expected_sha =
                                    parse_sha256sums_for_file(&sums_txt, &upd.download_filename);
                            }
                        }
                    }
                    if let Some(expected) = expected_sha {
                        match verify_file_sha256(&dest, &expected) {
                            Ok(true) => Ok((dest, true)),
                            Ok(false) => {
                                let _ = std::fs::remove_file(&dest);
                                Err("SHA-256 校验失败，已自动删除不安全安装包！".into())
                            }
                            Err(e) => {
                                let _ = std::fs::remove_file(&dest);
                                Err(format!("校验文件失败: {e}"))
                            }
                        }
                    } else {
                        Ok((dest, false))
                    }
                }
            };
            let _ = tx.send(EngineEvent::UpdateDownloadFinished { result: outcome });
        });
    }

    fn handle_update_download_finished(&mut self, result: Result<(PathBuf, bool), String>) {
        self.snapshot.update_status.downloading = false;
        self.snapshot.update_status.verifying = false;
        match result {
            Ok((path, verified)) => {
                self.snapshot.update_status.verified_local_path =
                    Some(path.to_string_lossy().to_string());
                self.snapshot.update_status.sha256_verified = verified;
                self.snapshot.update_status.status_message = if verified {
                    "SHA-256 校验通过，正在启动安装程序…".into()
                } else {
                    "下载完成，正在启动安装程序…".into()
                };
                self.snapshot.status_text = self.snapshot.update_status.status_message.clone();
                self.driver.launch_installer(&path);
            }
            Err(msg) => {
                self.snapshot.update_status.status_message = msg.clone();
                self.snapshot.status_text = msg;
            }
        }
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
                self.snapshot.ticket_expires_at = ticket.expires_at_unix_s;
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
        h.state.lock().await.update_windows(to_window_nodes(&wins));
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
            let ok = guard.revoke_controller(&id);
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
        (self.on_snapshot)(UiSnapshot {
            controller_connecting: true,
            ..self.snapshot.clone()
        });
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
        let endpoint = endpoint.with_decoder(CodecCapabilities {
            hevc_8bit_main: self.driver.probe_hevc_hardware(),
            max_fps: 144,
            max_bitrate_mbps: 500,
            ..Default::default()
        });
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
                    let observed_direct = session.observed_direct_addrs();
                    let observed_relays = session.observed_relay_urls();
                    store.refresh_known_host_addrs(host_id, &observed_direct, &observed_relays);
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
        (self.on_snapshot)(UiSnapshot {
            controller_connecting: true,
            ..self.snapshot.clone()
        });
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
        let endpoint = endpoint.with_decoder(CodecCapabilities {
            hevc_8bit_main: self.driver.probe_hevc_hardware(),
            max_fps: 144,
            max_bitrate_mbps: 500,
            ..Default::default()
        });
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
                let observed_direct = session.observed_direct_addrs();
                let observed_relays = session.observed_relay_urls();
                let mut store = TrustStore::load_or_default(&dir).unwrap_or_default();
                if store.refresh_known_host_addrs(host_id, &observed_direct, &observed_relays) {
                    let _ = store.save(&dir);
                }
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

    fn stream_preferences(&self) -> StreamPreferences {
        StreamPreferences {
            max_fps: self.config.target_fps,
            max_bitrate_mbps: self.config.max_bitrate_mbps,
            show_remote_cursor: self.config.show_remote_cursor,
            prefer_444: self.config.prefer_444,
            prefer_hdr: self.config.prefer_hdr,
        }
    }

    async fn attach_controller_session(
        &mut self,
        endpoint: NnEndpoint,
        mut session: ControllerSession,
    ) {
        let fast_input = session.create_fast_input_sender();
        self.preference_revision = self.preference_revision.wrapping_add(1);
        let controlling = session.granted_permissions.contains(PermissionMask::INPUT)
            && session.acquire_input_lease(30_000).await.is_ok();
        let mut setup_status = String::new();
        if controlling {
            if let Err(e) = session
                .set_stream_preferences(self.stream_preferences())
                .await
            {
                setup_status = format!("已连接，保留远端画质设置。{e}");
            }
        }

        let mut remote_modes = session
            .get_display_modes(0)
            .await
            .map(to_win_display_modes_view)
            .unwrap_or_default();

        // 若用户选择了「自适应客户端分辨率」或固定预设分辨率，连入瞬间自动切换（并在断连后自动恢复）
        if controlling && remote_modes.supported {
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
        let is_auto_policy = matches!(endpoint.policy(), NetworkPolicy::Auto);
        let initial_paths = session.paths();
        let initial_badge = format_path_badge(&initial_paths, is_auto_policy);
        let initial_channel_summary = format_channel_summary(&initial_paths, endpoint.policy());

        let conn = session.conn.clone();
        let session_arc = Arc::new(Mutex::new(session));
        let video_metrics = Arc::new(StdMutex::new(VideoRxMetrics::default()));

        // Reliable and FEC frames enter the same bounded per-window decoder queue.
        let rx_driver = Arc::clone(&self.driver);
        let drv_uni = Arc::clone(&self.driver);
        let rx_session = Arc::downgrade(&session_arc);
        let rx_metrics = Arc::clone(&video_metrics);
        let rx_tx = self.event_tx.clone();
        let geometry = Arc::new(StdMutex::new(HashMap::new()));
        let rx_geometry = geometry.clone();
        let receiver = session_arc.lock().await.video_receiver(move |au| {
            let mut windows = rx_geometry.lock().unwrap();
            let Some(epoch) = windows.get_mut(&au.window_epoch) else {
                return false;
            };
            *epoch = au.geometry_epoch;
            drop(windows);
            rx_metrics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .record(au);
            rx_driver.push_encoded_video_to_window(au)
        });
        let rx_task = tokio::spawn(async move {
            let conn_uni = conn.clone();
            let hub_uni = receiver.clone();
            let sess_uni = rx_session.clone();
            let uni_loop = async move {
                while let Ok(mut uni) = conn_uni.accept_uni().await {
                    let h = hub_uni.clone();
                    let drv = Arc::clone(&drv_uni);
                    let tx = rx_tx.clone();
                    let sess_fb = sess_uni.clone();
                    tokio::spawn(async move {
                        let Ok(kind) = read_stream_kind(&mut uni).await else {
                            return;
                        };
                        match kind {
                            StreamKind::VideoSegment => h.receive_stream(&mut uni).await,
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
                                        ControlMsg::HostPathFeedback {
                                            is_relay,
                                            bbr_bandwidth_bps,
                                            tx_bps,
                                            abr_target_bps,
                                            rtt_ms,
                                            min_rtt_ms,
                                            loss_pct,
                                            app_limited,
                                        } => {
                                            if let Some(sess) = sess_fb.upgrade() {
                                                sess.lock().await.apply_host_path_feedback(
                                                    is_relay,
                                                    bbr_bandwidth_bps,
                                                    tx_bps,
                                                    abr_target_bps,
                                                    rtt_ms,
                                                    min_rtt_ms,
                                                    loss_pct,
                                                    app_limited,
                                                );
                                            }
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

            let fec_loop = receiver.run(conn, rx_session);

            tokio::select! {
                _ = uni_loop => {}
                _ = fec_loop => {}
            }
        });

        // 1 秒实时遥测 + 每 2 秒续租 30 秒 InputLease，刷新网速/RTT/丢包/FPS 与 Parsec 风格 HUD
        let tel_session = Arc::clone(&session_arc);
        let tel_metrics = Arc::clone(&video_metrics);
        let tel_tx = self.event_tx.clone();
        let tel_ctrl_dir = self.ctrl_dir();
        let tel_host_id = self
            .active_persisted_target
            .as_ref()
            .and_then(|(_, s)| s.parse::<iroh::EndpointId>().ok());
        let telemetry_task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(1));
            let mut tick_count: u64 = 0;
            loop {
                ticker.tick().await;
                tick_count += 1;
                let mut guard = tel_session.lock().await;
                if !guard.is_alive() {
                    drop(guard);
                    let _ = tel_tx.send(EngineEvent::ControllerDropped);
                    break;
                }
                if tick_count == 3 {
                    if let Some(hid) = tel_host_id {
                        let direct = guard.observed_direct_addrs();
                        let relays = guard.observed_relay_urls();
                        if !direct.is_empty() || !relays.is_empty() {
                            if let Ok(mut store) = TrustStore::load_or_default(&tel_ctrl_dir) {
                                if store.refresh_known_host_addrs(hid, &direct, &relays) {
                                    let _ = store.save(&tel_ctrl_dir);
                                }
                            }
                        }
                    }
                }
                let badge = format_path_badge(&guard.paths(), is_auto_policy);
                let tel = guard.telemetry_snapshot();
                if tick_count % 2 == 1 && guard.granted_permissions.contains(PermissionMask::INPUT)
                {
                    // A read-only viewer or another lease holder is not a disconnect.
                    let _ = guard.acquire_input_lease(30_000).await;
                }
                drop(guard);
                let (fps, video_bps, width, height, codec_name) = tel_metrics
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .sample();
                let stats = WinControllerStatsView {
                    is_relay: tel.is_relay,
                    remote_addr: tel.remote_addr,
                    rtt_ms: tel.rtt_ms as f32,
                    rx_bps: tel.rx_bps.max(video_bps),
                    tx_bps: tel.tx_bps,
                    loss_pct: tel.loss_pct,
                    bbr_bandwidth_bps: tel.bbr_bandwidth_bps,
                    fps,
                    width,
                    height,
                    codec_name,
                };
                let _ = tel_tx.send(EngineEvent::ControllerTelemetryUpdated { badge, stats });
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
        self.snapshot.channel_summary = initial_channel_summary;
        self.snapshot.ctrl_nat_diag_code = endpoint.nat_diagnostics(Some(&session_arc.lock().await.paths())).diag_code;
        self.snapshot.remote_windows = to_remote_views(&remote_nodes);
        self.snapshot.remote_display_scale = remote_scale;
        self.snapshot.remote_display_modes = remote_modes;
        self.snapshot.status_text = setup_status;

        self.controller = Some(ActiveController {
            endpoint,
            session: session_arc,
            fast_input,
            rx_task,
            telemetry_task,
            window_geometry_epochs: geometry,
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
            c.session.lock().await.stop_video();
            c.endpoint.close().await;
        }
        self.snapshot.controller_connected = false;
        self.snapshot.path_badge.clear();
        self.snapshot.channel_summary.clear();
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
        let endpoint = endpoint.with_decoder(CodecCapabilities {
            hevc_8bit_main: self.driver.probe_hevc_hardware(),
            max_fps: 144,
            max_bitrate_mbps: 500,
            ..Default::default()
        });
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
                let observed_direct = session.observed_direct_addrs();
                let observed_relays = session.observed_relay_urls();
                let mut store = TrustStore::load_or_default(&dir).unwrap_or_default();
                if store.refresh_known_host_addrs(host_id, &observed_direct, &observed_relays) {
                    let _ = store.save(&dir);
                }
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
            c.session.lock().await.stop_video();
            c.endpoint.close().await;
        }
        self.snapshot.controller_connected = false;
        self.snapshot.path_badge.clear();
        self.snapshot.channel_summary.clear();
        self.snapshot.remote_windows.clear();
        self.snapshot.remote_display_scale = WinDisplayScaleView::default();
        self.snapshot.remote_display_modes = WinDisplayModesView::default();
        self.snapshot.status_text.clear();
        self.emit_snapshot();
    }

    async fn set_remote_display_scale(&mut self, display_index: u32, scale_pct: u32) {
        let Some(ref c) = self.controller else {
            return;
        };
        let update = c
            .session
            .lock()
            .await
            .set_display_scale(display_index, scale_pct)
            .await;
        match update {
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
        let update = c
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
            .await;
        match update {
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
        // The Hello exchange already carries the probed decoder capabilities.
        let preferred = None;
        let subscription = c
            .session
            .lock()
            .await
            .subscribe_target(scope, preferred)
            .await;
        match subscription {
            Ok((window_epoch, geometry_epoch, profile)) => {
                if c.window_geometry_epochs
                    .lock()
                    .unwrap()
                    .insert(window_epoch, geometry_epoch)
                    .is_some()
                {
                    return;
                }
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
                        let mut session = c.session.lock().await;
                        let _ = session.request_keyframe(window_epoch, false).await;
                        let limit = if session.verifies_video_profile {
                            format!("上限 {} fps", profile.max_fps)
                        } else {
                            "帧率上限未确认".into()
                        };
                        self.snapshot.status_text =
                            format!("已打开远端窗口（{:?}，{limit}）", profile.codec);
                    }
                    Err(e) => {
                        let _ = c
                            .session
                            .lock()
                            .await
                            .unsubscribe_target(window_epoch)
                            .await;
                        c.window_geometry_epochs
                            .lock()
                            .unwrap()
                            .remove(&window_epoch);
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
            RemoteWindowEvent::CycleStatsOverlayMode { .. } => {
                let next = self.config.stats_overlay_mode.next();
                self.config.stats_overlay_mode = next;
                self.config.save(&self.data_root);
                self.snapshot.stats_overlay_mode = next;
                self.push_hud_to_open_windows();
                self.emit_snapshot();
            }
        }
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn to_win_active_session_view(s: nn_core::ActiveSessionInfo) -> WinActiveSessionView {
    WinActiveSessionView {
        session_id: s.session_id,
        peer_id: s.peer_id,
        client_label: s.client_label,
        read_only: s.read_only,
        remote_addr: s.remote_addr,
        is_relay: s.is_relay,
        rtt_ms: s.rtt_ms as f32,
        tx_bps: s.tx_bps,
        rx_bps: s.rx_bps,
        active_streams: s.active_streams,
        connected_at_unix_s: s.connected_at_unix_s,
    }
}

fn format_bps_hud(bps: u64) -> String {
    if bps >= 1_000_000 {
        format!("{:.1} Mbps", (bps as f64) / 1_000_000.0)
    } else if bps >= 1_000 {
        format!("{:.0} Kbps", (bps as f64) / 1_000.0)
    } else {
        format!("{bps} bps")
    }
}

fn classify_remote_path_kind(is_relay: bool, remote_addr: &str) -> (&'static str, &'static str) {
    if is_relay {
        return ("Relay", "加密中继");
    }
    let raw = remote_addr.strip_prefix("ip:").unwrap_or(remote_addr);
    if let Ok(sock) = raw.parse::<std::net::SocketAddr>() {
        if nn_core::policy::is_tailscale_ip(sock.ip()) {
            return ("Tailscale", "Tailscale 直连");
        }
        if nn_core::policy::is_lan_private_ip(sock.ip()) {
            return ("LAN", "局域网直连");
        }
        if sock.is_ipv6() {
            return ("IPv6", "IPv6 直连");
        }
    }
    ("P2P", "P2P 直连")
}

fn clean_remote_addr_display(remote_addr: &str) -> &str {
    remote_addr
        .strip_prefix("ip:")
        .or_else(|| remote_addr.strip_prefix("relay:"))
        .unwrap_or(remote_addr)
}

fn format_stats_hud_suffix(mode: WinStatsOverlayMode, s: &WinControllerStatsView) -> String {
    match mode {
        WinStatsOverlayMode::Off => String::new(),
        WinStatsOverlayMode::Compact => {
            let (kind, _) = classify_remote_path_kind(s.is_relay, &s.remote_addr);
            let res = if s.width > 0 && s.height > 0 {
                format!(" · {} {}×{}", s.codec_name, s.width, s.height)
            } else {
                String::new()
            };
            format!(
                "{kind} {:.1}ms · {:.0}fps · ↓{}{res}",
                s.rtt_ms,
                s.fps,
                format_bps_hud(s.rx_bps)
            )
        }
        WinStatsOverlayMode::Detailed => {
            let (kind, _) = classify_remote_path_kind(s.is_relay, &s.remote_addr);
            let bbr = s
                .bbr_bandwidth_bps
                .filter(|&b| b > 0)
                .map(|b| format!(" · BW {}", format_bps_hud(b)))
                .unwrap_or_default();
            let res = if s.width > 0 && s.height > 0 {
                format!(" · {} {}×{}", s.codec_name, s.width, s.height)
            } else {
                String::new()
            };
            format!(
                "{kind} {:.1}ms · ↓{} ↑{} · {:.0}fps · Loss {:.1}%{bbr}{res}",
                s.rtt_ms,
                format_bps_hud(s.rx_bps),
                format_bps_hud(s.tx_bps),
                s.fps,
                s.loss_pct
            )
        }
    }
}

fn format_path_badge(paths: &[nn_core::PathSnapshot], is_auto: bool) -> String {
    if let Some(sel) = paths.iter().find(|p| p.is_selected).or_else(|| paths.first()) {
        let (_, kind) = classify_remote_path_kind(sel.is_relay, &sel.remote_addr);
        let addr = clean_remote_addr_display(&sel.remote_addr);
        let speed = if sel.rx_bps > 0 {
            format!(" · ↓{}", format_bps_hud(sel.rx_bps))
        } else {
            String::new()
        };
        let max_bw = if sel.max_bandwidth_bps > 0 {
            format!(" · 上限 {}", format_bps_hud(sel.max_bandwidth_bps))
        } else {
            String::new()
        };
        if is_auto {
            format!("自动优选 · {kind} · {:.1} ms{speed}{max_bw} · {addr}", sel.rtt_ms)
        } else {
            format!("{kind} · {:.1} ms{speed}{max_bw} · {addr}", sel.rtt_ms)
        }
    } else {
        String::new()
    }
}

fn format_channel_summary(paths: &[nn_core::PathSnapshot], policy: &NetworkPolicy) -> String {
    let mut lines = Vec::new();
    for p in paths {
        let (_, kind) = classify_remote_path_kind(p.is_relay, &p.remote_addr);
        let mark = if p.is_selected { "●" } else { "○" };
        let role = if p.is_selected {
            if matches!(policy, NetworkPolicy::Auto) {
                "自动优选"
            } else {
                "当前使用"
            }
        } else if p.is_probed_candidate {
            "已测通"
        } else {
            "待命"
        };
        let speed = if p.rx_bps > 0 {
            format!("↓{}", format_bps_hud(p.rx_bps))
        } else if p.tx_bps > 0 {
            format!("↑{}", format_bps_hud(p.tx_bps))
        } else {
            "待命".to_string()
        };
        let max_bw = format_bps_hud(if p.max_bandwidth_bps > 0 {
            p.max_bandwidth_bps
        } else {
            p.protocol_cap_bps
        });
        let bw_prefix = if p.bandwidth_measured { "实测" } else { "上限" };
        let trap_tag = if p.is_low_bandwidth_trap { " [低延迟窄带宽]" } else { "" };
        lines.push(format!(
            "{mark} {kind} [{role}]  速度 {speed}  延迟 {:.1} ms  最大带宽 {bw_prefix} {max_bw}{trap_tag}",
            p.rtt_ms
        ));
    }
    lines.join("\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use nn_win_platform::{WinCodecKind, WinInsets};
    type MockCapture = (Arc<dyn Fn(EncodedPacket) + Send + Sync>, EncodedPacket);

    #[derive(Default)]
    struct MockDriver {
        received_frames: StdMutex<u64>,
        received_inputs: StdMutex<Vec<String>>,
        host_clipboard: StdMutex<String>,
        ctrl_clipboard: StdMutex<String>,
        active_captures: StdMutex<Vec<u64>>,
        callbacks: StdMutex<HashMap<u64, MockCapture>>,
        last_hud_suffix: StdMutex<String>,
        mock_http_text: StdMutex<HashMap<String, String>>,
        mock_download_bytes: StdMutex<Vec<u8>>,
        launched_installers: StdMutex<Vec<PathBuf>>,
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
        fn start_capture(
            &self,
            spec: &nn_core::CaptureSpec,
            on_packet: Arc<dyn Fn(EncodedPacket) + Send + Sync>,
            _on_lost: Arc<dyn Fn(u64) + Send + Sync>,
        ) -> Result<(), String> {
            let window_epoch = spec.id;
            let codec = WinCodecKind::H264;
            self.active_captures.lock().unwrap().push(window_epoch);
            let packet = EncodedPacket {
                capture_gen: 1,
                is_idr: true,
                pts_us: 1000,
                codec,
                coded_width: 800,
                coded_height: 608,
                visible_width: 800,
                visible_height: 600,
                annex_b: Bytes::from_static(&[0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1E]),
            };
            self.callbacks
                .lock()
                .unwrap()
                .insert(window_epoch, (on_packet.clone(), packet.clone()));
            on_packet(packet);
            Ok(())
        }
        fn stop_capture(&self, window_epoch: u64) {
            self.callbacks.lock().unwrap().remove(&window_epoch);
            self.active_captures
                .lock()
                .unwrap()
                .retain(|&w| w != window_epoch);
        }
        fn stop_all_captures(&self) {
            self.callbacks.lock().unwrap().clear();
            self.active_captures.lock().unwrap().clear();
        }
        fn request_capture_keyframe(&self, window_epoch: u64) {
            let cb = self.callbacks.lock().unwrap().get(&window_epoch).cloned();
            if let Some((cb, pkt)) = cb {
                cb(pkt);
            }
        }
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
        fn set_remote_stats_hud(&self, suffix: &str) {
            *self.last_hud_suffix.lock().unwrap() = suffix.to_string();
        }
        fn http_get_text(&self, url: &str) -> Result<String, String> {
            self.mock_http_text
                .lock()
                .unwrap()
                .get(url)
                .cloned()
                .ok_or_else(|| format!("404 {url}"))
        }
        fn http_download_file(
            &self,
            _url: &str,
            dest: &Path,
            on_progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
        ) -> Result<u64, String> {
            if let Some(parent) = dest.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let bytes = self.mock_download_bytes.lock().unwrap().clone();
            std::fs::write(dest, &bytes).map_err(|e| e.to_string())?;
            on_progress(bytes.len() as u64, bytes.len() as u64);
            Ok(bytes.len() as u64)
        }
        fn launch_installer(&self, path: &Path) {
            self.launched_installers
                .lock()
                .unwrap()
                .push(path.to_path_buf());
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

        let wire = *engine
            .controller
            .as_ref()
            .unwrap()
            .window_geometry_epochs
            .lock()
            .unwrap()
            .keys()
            .next()
            .unwrap();
        assert_ne!(wire, 1001);
        // 4. 键鼠输入 + 双向剪贴板
        engine
            .handle_event(EngineEvent::RemoteWindow(RemoteWindowEvent::Input {
                window_epoch: wire,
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
                window_epoch: wire,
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

    #[tokio::test]
    async fn win_engine_host_kick_hud_and_verified_auto_update() {
        let tmp = std::env::temp_dir().join(format!(
            "nn-win-upd-test-{}",
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let driver = Arc::new(MockDriver::default());
        let last_snap = Arc::new(StdMutex::new(UiSnapshot::default()));
        let snap_ref = Arc::clone(&last_snap);

        let (mut engine, _tx, mut rx) = AppEngine::new(
            tmp.clone(),
            Arc::clone(&driver),
            Arc::new(move |s| {
                *snap_ref.lock().unwrap() = s;
            }),
        );

        // 1. 启动 Host 并连入，验证被控会话列表可见且可一键踢出
        engine
            .start_host_with_policy_and_port(NetworkPolicy::LoopbackOnly, 0, false)
            .await;
        let ticket = last_snap.lock().unwrap().current_ticket.clone();
        engine
            .connect_with_ticket(NetworkPolicy::LoopbackOnly, &ticket)
            .await;

        let mut found_session_id = None;
        for _ in 0..20 {
            while let Ok(ev) = rx.try_recv() {
                let _ = engine.handle_event(ev).await;
            }
            if let Some(s) = last_snap.lock().unwrap().active_host_sessions.first() {
                found_session_id = Some(s.session_id);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let sid = found_session_id.expect("Host 应能看到活跃连入会话");

        // 2. 切换 Parsec HUD 模式（Compact -> Detailed -> Off -> Compact）
        engine
            .handle_event(EngineEvent::RemoteWindow(
                RemoteWindowEvent::CycleStatsOverlayMode { window_epoch: 1 },
            ))
            .await;
        assert_eq!(
            last_snap.lock().unwrap().stats_overlay_mode,
            WinStatsOverlayMode::Detailed
        );
        assert!(driver.last_hud_suffix.lock().unwrap().contains("Loss"));

        engine
            .handle_event(EngineEvent::RemoteWindow(
                RemoteWindowEvent::CycleStatsOverlayMode { window_epoch: 1 },
            ))
            .await;
        assert_eq!(
            last_snap.lock().unwrap().stats_overlay_mode,
            WinStatsOverlayMode::Off
        );
        assert!(driver.last_hud_suffix.lock().unwrap().is_empty());

        // 3. 被控端一键断开连入会话
        engine
            .handle_event(EngineEvent::Ui(UiCommand::DisconnectHostSession {
                session_id: sid,
            }))
            .await;
        assert!(last_snap.lock().unwrap().active_host_sessions.is_empty());

        // 4. 自动更新流程：先测试 SHA-256 不匹配时必须删包且严禁拉起安装程序
        let payload = b"fake-signed-windows-installer-bytes".to_vec();
        let good_sha = nn_core::sha256_hex(&payload);
        let bad_sha = "0".repeat(64);
        *driver.mock_download_bytes.lock().unwrap() = payload.clone();

        let mirror_url = "https://dl.example.com/latest.json";
        let make_manifest = |sha: &str| {
            format!(
                r#"{{
                    "tag_name": "v9.9.9",
                    "body": "Auto-update test",
                    "downloads": {{
                        "windows_x64_setup": {{
                            "url": "https://dl.example.com/NNRemote-v9.9.9-windows-x64-setup.exe",
                            "filename": "NNRemote-v9.9.9-windows-x64-setup.exe",
                            "size": {},
                            "sha256": "{sha}"
                        }}
                    }}
                }}"#,
                payload.len()
            )
        };

        engine
            .handle_event(EngineEvent::Ui(UiCommand::SetAutoUpdatePrefs {
                auto_check: true,
                frequency: nn_win_platform::WinUpdateFrequency::Daily,
                auto_download: false,
                custom_mirror: mirror_url.into(),
            }))
            .await;
        driver
            .mock_http_text
            .lock()
            .unwrap()
            .insert(mirror_url.into(), make_manifest(&bad_sha));

        engine
            .handle_event(EngineEvent::Ui(UiCommand::CheckUpdates {
                user_initiated: true,
            }))
            .await;
        for _ in 0..30 {
            while let Ok(ev) = rx.try_recv() {
                let _ = engine.handle_event(ev).await;
            }
            if last_snap.lock().unwrap().update_status.update_available {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(last_snap.lock().unwrap().update_status.update_available);

        engine
            .handle_event(EngineEvent::Ui(UiCommand::DownloadAndInstallUpdate))
            .await;
        for _ in 0..30 {
            while let Ok(ev) = rx.try_recv() {
                let _ = engine.handle_event(ev).await;
            }
            if !last_snap.lock().unwrap().update_status.downloading {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            driver.launched_installers.lock().unwrap().is_empty(),
            "SHA-256 不匹配绝不能启动安装程序"
        );
        assert!(
            !default_downloads_dir()
                .join("Updates")
                .join("NNRemote-v9.9.9-windows-x64-setup.exe")
                .exists(),
            "校验失败的脏安装包必须被删除"
        );

        // 5. 替换为正确 SHA-256：校验通过后应自动启动已验证安装包
        driver
            .mock_http_text
            .lock()
            .unwrap()
            .insert(mirror_url.into(), make_manifest(&good_sha));
        engine
            .handle_event(EngineEvent::Ui(UiCommand::CheckUpdates {
                user_initiated: true,
            }))
            .await;
        for _ in 0..30 {
            while let Ok(ev) = rx.try_recv() {
                let _ = engine.handle_event(ev).await;
            }
            if last_snap.lock().unwrap().update_status.sha256.as_deref() == Some(good_sha.as_str()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        engine
            .handle_event(EngineEvent::Ui(UiCommand::DownloadAndInstallUpdate))
            .await;
        for _ in 0..30 {
            while let Ok(ev) = rx.try_recv() {
                let _ = engine.handle_event(ev).await;
            }
            if !driver.launched_installers.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(driver.launched_installers.lock().unwrap().len(), 1);
        assert!(last_snap.lock().unwrap().update_status.sha256_verified);
        let _ = std::fs::remove_file(
            default_downloads_dir()
                .join("Updates")
                .join("NNRemote-v9.9.9-windows-x64-setup.exe"),
        );

        assert!(!engine.handle_event(EngineEvent::Ui(UiCommand::Shutdown)).await);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
