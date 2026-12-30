//! 窄 C-ABI 导出层（供 macOS Swift 与外部原生壳调用）：
//! - 严格遵循「同步借用仅到回调返回前，跨异步队列一律持有不可变 `Bytes`/`Arc`」内存安全纪律；
//! - 所有边界均用 `catch_unwind` 隔离，绝不让 Rust panic 跨越 FFI 边界。

use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;

use bytes::Bytes;
use iroh::{EndpointAddr, EndpointId};
use tokio::runtime::Runtime;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::audio::{read_audio_packet, AudioPacket};
use crate::file_transfer::{default_downloads_dir, receive_file_stream, ReceivedFileInfo};
use crate::identity::{DeviceIdentity, PairingTicket, PermissionMask, TrustStore};
use crate::media::{
    EncodedAccessUnit, FrameKind, NegotiatedVideoProfile, VideoCodec, VideoColorSpace,
};
use crate::policy::NetworkPolicy;
use crate::proto::{
    read_control_msg, read_stream_kind, CodecCapabilities, ControlMsg, DisplayModesInfo,
    InputAction, StreamKind, StreamPreferences,
};
use crate::transport::{
    handle_host_connection, notify_display_color_change, ControllerSession, FastInputSender,
    HostHooks, HostState, NnEndpoint, TargetDisplayState,
};
use crate::video_send::CaptureSpec;
use crate::updater::{
    parse_github_release_json, parse_release_json_for_platform, parse_sha256sums_for_file,
    update_check_urls, update_check_urls_with_custom,
};
use crate::window::{CursorShapeUpdate, ShareScope, SystemCursorShape, WindowNode};

pub const NN_POLICY_TAILNET_ONLY: u8 = 1;
pub const NN_POLICY_LAN_AND_TAILNET: u8 = 2;
pub const NN_POLICY_ALLOW_SELF_HOSTED_WAN: u8 = 3;
pub const NN_POLICY_LOOPBACK_ONLY: u8 = 4;
pub const NN_POLICY_PUBLIC_P2P: u8 = 5;
pub const NN_POLICY_AUTO: u8 = 6;
pub const NN_POLICY_LAN_ONLY: u8 = 7;

pub const NN_SCOPE_SINGLE_WINDOW: u8 = 1;
pub const NN_SCOPE_AUTHORIZED_APP: u8 = 2;
pub const NN_SCOPE_DISPLAY: u8 = 3;

pub const NN_INPUT_KEY_DOWN: u8 = 1;
pub const NN_INPUT_KEY_UP: u8 = 2;
pub const NN_INPUT_MOUSE_MOVE: u8 = 3;
pub const NN_INPUT_MOUSE_DOWN: u8 = 4;
pub const NN_INPUT_MOUSE_UP: u8 = 5;
pub const NN_INPUT_MOUSE_CLICK: u8 = 6;
pub const NN_INPUT_SCROLL: u8 = 7;
pub const NN_INPUT_IME_COMMIT: u8 = 8;

pub const NN_CURSOR_ARROW: u8 = 1;
pub const NN_CURSOR_IBEAM: u8 = 2;
pub const NN_CURSOR_POINTER: u8 = 3;
pub const NN_CURSOR_RESIZE_EW: u8 = 4;
pub const NN_CURSOR_RESIZE_NS: u8 = 5;
pub const NN_CURSOR_CROSSHAIR: u8 = 6;

pub const NN_CODEC_H264_8BIT: u8 = 1;
pub const NN_CODEC_HEVC_8BIT_MAIN: u8 = 2;
pub const NN_CODEC_HEVC_10BIT_MAIN10: u8 = 3;
pub const NN_CODEC_HEVC_8BIT_444: u8 = 4;
pub const NN_CODEC_HEVC_10BIT_444: u8 = 5;

pub const NN_COLOR_SDR_BT709: u8 = 0;
pub const NN_COLOR_HDR10_PQ: u8 = 1;

/// `caps_json` 边界校验硬长度上限（4 KiB，§3.4）。
const MAX_CAPS_JSON_BYTES: usize = 4096;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NnCaptureSpecC {
    pub capture_id: u64,
    pub scope_kind: u8,
    pub target_id: u64,
    pub codec: u8,
    pub color_space: u8,
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
    pub max_bitrate_mbps: u32,
    pub show_remote_cursor: bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NnTargetDisplayStateC {
    pub hdr_active: bool,
    pub sdr_white_nits: u16,
    pub max_luminance_nits: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NnHostVideoCallbacksV2 {
    pub user_ctx: *mut c_void,
    pub prepare_capture: Option<extern "C" fn(*mut c_void, *const NnCaptureSpecC) -> i32>,
    pub cancel_prepared_capture: Option<extern "C" fn(*mut c_void, u64)>,
    pub activate_capture: Option<extern "C" fn(*mut c_void, *const NnCaptureSpecC)>,
    pub on_target_bitrate: Option<extern "C" fn(*mut c_void, u64, u32, u8)>,
    pub query_display_state:
        Option<extern "C" fn(*mut c_void, u8, u64, *mut NnTargetDisplayStateC)>,
}

unsafe impl Send for NnHostVideoCallbacksV2 {}
unsafe impl Sync for NnHostVideoCallbacksV2 {}

impl NnHostVideoCallbacksV2 {
    fn is_complete(&self) -> bool {
        self.prepare_capture.is_some()
            && self.cancel_prepared_capture.is_some()
            && self.activate_capture.is_some()
            && self.on_target_bitrate.is_some()
    }
}

fn scope_to_c(scope: ShareScope) -> (u8, u64) {
    match scope {
        ShareScope::SingleWindow { window_id } => (NN_SCOPE_SINGLE_WINDOW, window_id),
        ShareScope::AuthorizedApp { app_pid } => (NN_SCOPE_AUTHORIZED_APP, app_pid as u64),
        ShareScope::Display { display_id } => (NN_SCOPE_DISPLAY, display_id as u64),
    }
}

fn spec_to_c(spec: &CaptureSpec) -> NnCaptureSpecC {
    let (scope_kind, target_id) = scope_to_c(spec.scope);
    NnCaptureSpecC {
        capture_id: spec.id,
        scope_kind,
        target_id,
        codec: spec.profile.codec as u8,
        color_space: spec.profile.color_space as u8,
        max_width: spec.profile.max_width,
        max_height: spec.profile.max_height,
        max_fps: spec.profile.max_fps,
        max_bitrate_mbps: spec.prefs.max_bitrate_mbps,
        show_remote_cursor: spec.prefs.show_remote_cursor,
    }
}

/// 严格解析 C-ABI `caps_json`：空指针返回保守默认；超 4 KiB 或非法 JSON 失败关闭返回 Err。
fn parse_caps_json_bounded(ptr: *const c_char) -> Result<CodecCapabilities, ()> {
    if ptr.is_null() {
        return Ok(CodecCapabilities::default());
    }
    let cstr = unsafe { CStr::from_ptr(ptr) };
    let bytes = cstr.to_bytes();
    if bytes.is_empty() {
        return Ok(CodecCapabilities::default());
    }
    if bytes.len() > MAX_CAPS_JSON_BYTES {
        return Err(());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ())?;
    let mut caps: CodecCapabilities = serde_json::from_str(text).map_err(|_| ())?;
    if caps.max_width == 0 || caps.max_height == 0 || caps.max_fps == 0 {
        return Err(());
    }
    caps.max_fps = caps.max_fps.min(144);
    caps.max_bitrate_mbps = caps.max_bitrate_mbps.min(500);
    Ok(caps)
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NnVideoFrameHeaderC {
    pub window_epoch: u64,
    pub geometry_epoch: u64,
    pub codec_config_gen: u32,
    pub segment_id: u64,
    pub frame_seq: u64,
    pub pts_us: u64,
    pub codec: u8,
    pub kind: u8,
    pub coded_width: u16,
    pub coded_height: u16,
    pub visible_width: u16,
    pub visible_height: u16,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NnInputEventC {
    pub window_epoch: u64,
    pub geometry_epoch: u64,
    pub input_seq: u64,
    pub action_kind: u8,
    pub button: u8,
    pub scancode: u32,
    pub norm_x: f32,
    pub norm_y: f32,
    pub delta_x: f32,
    pub delta_y: f32,
    pub utf8_text: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NnHostCallbacksC {
    pub user_ctx: *mut c_void,
    pub on_subscribe: Option<extern "C" fn(*mut c_void, u64, u8, u64, u8)>,
    pub on_unsubscribe: Option<extern "C" fn(*mut c_void, u64)>,
    pub on_resize: Option<extern "C" fn(*mut c_void, u64, u32, u32)>,
    pub on_keyframe_requested: Option<extern "C" fn(*mut c_void, u64, bool)>,
    pub on_input: Option<extern "C" fn(*mut c_void, *const NnInputEventC)>,
    pub on_release_keys: Option<extern "C" fn(*mut c_void, *const u32, usize)>,
    pub on_clipboard_text: Option<extern "C" fn(*mut c_void, *const c_char)>,
    pub on_bitrate_target: Option<extern "C" fn(*mut c_void, u32, u8)>,
}

unsafe impl Send for NnHostCallbacksC {}
unsafe impl Sync for NnHostCallbacksC {}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NnControllerCallbacksC {
    pub user_ctx: *mut c_void,
    pub on_video_frame:
        Option<extern "C" fn(*mut c_void, *const NnVideoFrameHeaderC, *const u8, usize)>,
    pub on_clipboard_text: Option<extern "C" fn(*mut c_void, *const c_char)>,
    pub on_cursor_shape: Option<extern "C" fn(*mut c_void, u8, bool, bool)>,
}

unsafe impl Send for NnControllerCallbacksC {}
unsafe impl Sync for NnControllerCallbacksC {}

#[derive(Clone, Copy)]
struct SendControllerCb(NnControllerCallbacksC);
unsafe impl Send for SendControllerCb {}
unsafe impl Sync for SendControllerCb {}

impl SendControllerCb {
    fn invoke_video(&self, hdr: &NnVideoFrameHeaderC, data: &[u8]) {
        if let Some(f) = self.0.on_video_frame {
            f(self.0.user_ctx, hdr, data.as_ptr(), data.len());
        }
    }

    fn invoke_clipboard(&self, text: &str) {
        if let Some(f) = self.0.on_clipboard_text {
            if let Ok(cs) = CString::new(text) {
                f(self.0.user_ctx, cs.as_ptr());
            }
        }
    }

    fn invoke_cursor(&self, update: &CursorShapeUpdate) {
        if let Some(f) = self.0.on_cursor_shape {
            let code = match update.shape {
                SystemCursorShape::Arrow => NN_CURSOR_ARROW,
                SystemCursorShape::IBeam => NN_CURSOR_IBEAM,
                SystemCursorShape::Pointer => NN_CURSOR_POINTER,
                SystemCursorShape::ResizeEW => NN_CURSOR_RESIZE_EW,
                SystemCursorShape::ResizeNS => NN_CURSOR_RESIZE_NS,
                SystemCursorShape::Crosshair => NN_CURSOR_CROSSHAIR,
                _ => NN_CURSOR_ARROW,
            };
            f(self.0.user_ctx, code, update.visible, update.captured_in_video);
        }
    }
}

pub type NnFileReceivedFn =
    Option<extern "C" fn(*mut c_void, *const c_char, *const c_char, u64)>;
pub type NnAudioPcmFn =
    Option<extern "C" fn(*mut c_void, u64, u32, u8, *const i16, usize)>;
pub type NnHostGetDisplayModesFn =
    Option<extern "C" fn(*mut c_void, u32, *mut c_char, usize) -> usize>;
pub type NnHostSetDisplayModeFn =
    Option<extern "C" fn(*mut c_void, u32, u32, u32, u32, bool, *mut c_char, usize) -> i32>;
pub type NnHostSetStreamPrefsFn = Option<extern "C" fn(*mut c_void, u32, u32, bool)>;
pub type NnHostSessionDisconnectedFn = Option<extern "C" fn(*mut c_void)>;

#[derive(Clone, Copy, Default)]
struct ExtraCallbacks {
    audio_ctx: usize,
    audio_fn: NnAudioPcmFn,
    file_ctx: usize,
    file_fn: NnFileReceivedFn,
    display_ctx: usize,
    get_display_modes_fn: NnHostGetDisplayModesFn,
    set_display_mode_fn: NnHostSetDisplayModeFn,
    set_stream_prefs_fn: NnHostSetStreamPrefsFn,
    session_disconnected_fn: NnHostSessionDisconnectedFn,
}

impl ExtraCallbacks {
    fn invoke_audio(&self, pts_us: u64, sample_rate: u32, channels: u8, pcm: &[i16]) {
        if let Some(f) = self.audio_fn {
            f(
                self.audio_ctx as *mut c_void,
                pts_us,
                sample_rate,
                channels,
                pcm.as_ptr(),
                pcm.len(),
            );
        }
    }

    fn invoke_file(&self, info: &ReceivedFileInfo) {
        if let Some(f) = self.file_fn {
            if let (Ok(c_name), Ok(c_path)) = (
                CString::new(info.filename.as_str()),
                CString::new(info.saved_path.to_string_lossy().as_ref()),
            ) {
                f(
                    self.file_ctx as *mut c_void,
                    c_name.as_ptr(),
                    c_path.as_ptr(),
                    info.total_bytes,
                );
            }
        }
    }
}

struct CBridgeHostHooks {
    cb: NnHostCallbacksC,
    extra: Arc<std::sync::Mutex<ExtraCallbacks>>,
    video_v2: Option<NnHostVideoCallbacksV2>,
}

impl HostHooks for CBridgeHostHooks {
    fn verifies_video_profile(&self) -> bool {
        self.video_v2.as_ref().is_some_and(|v| v.is_complete())
    }

    fn query_target_display_state(&self, scope: ShareScope) -> TargetDisplayState {
        let Some(v2) = self.video_v2 else {
            return TargetDisplayState::default();
        };
        let Some(f) = v2.query_display_state else {
            return TargetDisplayState::default();
        };
        let (kind, id) = scope_to_c(scope);
        let mut out = NnTargetDisplayStateC::default();
        f(v2.user_ctx, kind, id, &mut out);
        TargetDisplayState {
            hdr_active: out.hdr_active,
            sdr_white_nits: out.sdr_white_nits,
            max_luminance_nits: out.max_luminance_nits,
        }
    }

    fn prepare_capture(&self, spec: &CaptureSpec) -> crate::Result<()> {
        let Some(v2) = self.video_v2 else {
            return Ok(());
        };
        let Some(f) = v2.prepare_capture else {
            return Ok(());
        };
        let c_spec = spec_to_c(spec);
        if f(v2.user_ctx, &c_spec) == 0 {
            Ok(())
        } else {
            Err(crate::NnError::Transport("Mac Host 采集器准备失败".into()))
        }
    }

    fn cancel_prepared_capture(&self, id: u64) {
        if let Some(v2) = self.video_v2 {
            if let Some(f) = v2.cancel_prepared_capture {
                f(v2.user_ctx, id);
            }
        }
    }

    fn activate_capture(&self, spec: &CaptureSpec) {
        if let Some(v2) = self.video_v2 {
            if let Some(f) = v2.activate_capture {
                let c_spec = spec_to_c(spec);
                f(v2.user_ctx, &c_spec);
                return;
            }
        }
        self.on_subscribe(spec.id, spec.scope, &spec.profile);
    }

    fn on_target_bitrate(&self, id: u64, bitrate: u32, fec: u8) {
        if let Some(v2) = self.video_v2 {
            if let Some(f) = v2.on_target_bitrate {
                f(v2.user_ctx, id, bitrate, fec);
                return;
            }
        }
        self.on_bitrate_target(bitrate, fec);
    }

    fn on_subscribe(
        &self,
        window_epoch: u64,
        scope: ShareScope,
        profile: &NegotiatedVideoProfile,
    ) {
        if let Some(f) = self.cb.on_subscribe {
            let (kind, id) = match scope {
                ShareScope::SingleWindow { window_id } => (NN_SCOPE_SINGLE_WINDOW, window_id),
                ShareScope::AuthorizedApp { app_pid } => (NN_SCOPE_AUTHORIZED_APP, app_pid as u64),
                ShareScope::Display { display_id } => (NN_SCOPE_DISPLAY, display_id as u64),
            };
            f(self.cb.user_ctx, window_epoch, kind, id, profile.codec as u8);
        }
    }

    fn on_unsubscribe(&self, window_epoch: u64) {
        if let Some(f) = self.cb.on_unsubscribe {
            f(self.cb.user_ctx, window_epoch);
        }
    }

    fn on_resize(&self, window_epoch: u64, logical_width: u32, logical_height: u32) {
        if let Some(f) = self.cb.on_resize {
            f(self.cb.user_ctx, window_epoch, logical_width, logical_height);
        }
    }

    fn on_keyframe_requested(&self, window_epoch: u64, due_to_congestion: bool) {
        if let Some(f) = self.cb.on_keyframe_requested {
            f(self.cb.user_ctx, window_epoch, due_to_congestion);
        }
    }

    fn on_input(&self, window_epoch: u64, geometry_epoch: u64, action: &InputAction) {
        if let Some(f) = self.cb.on_input {
            let mut c_text: Option<CString> = None;
            let mut ev = NnInputEventC {
                window_epoch,
                geometry_epoch,
                input_seq: 0,
                action_kind: 0,
                button: 0,
                scancode: 0,
                norm_x: 0.0,
                norm_y: 0.0,
                delta_x: 0.0,
                delta_y: 0.0,
                utf8_text: ptr::null(),
            };
            match action {
                InputAction::KeyDown { scancode } => {
                    ev.action_kind = NN_INPUT_KEY_DOWN;
                    ev.scancode = *scancode;
                }
                InputAction::KeyUp { scancode } => {
                    ev.action_kind = NN_INPUT_KEY_UP;
                    ev.scancode = *scancode;
                }
                InputAction::MouseMove { norm_x, norm_y } => {
                    ev.action_kind = NN_INPUT_MOUSE_MOVE;
                    ev.norm_x = *norm_x;
                    ev.norm_y = *norm_y;
                }
                InputAction::MouseDown {
                    button,
                    norm_x,
                    norm_y,
                } => {
                    ev.action_kind = NN_INPUT_MOUSE_DOWN;
                    ev.button = *button;
                    ev.norm_x = *norm_x;
                    ev.norm_y = *norm_y;
                }
                InputAction::MouseUp {
                    button,
                    norm_x,
                    norm_y,
                } => {
                    ev.action_kind = NN_INPUT_MOUSE_UP;
                    ev.button = *button;
                    ev.norm_x = *norm_x;
                    ev.norm_y = *norm_y;
                }
                InputAction::MouseClick {
                    button,
                    norm_x,
                    norm_y,
                } => {
                    ev.action_kind = NN_INPUT_MOUSE_CLICK;
                    ev.button = *button;
                    ev.norm_x = *norm_x;
                    ev.norm_y = *norm_y;
                }
                InputAction::Scroll {
                    delta_x,
                    delta_y,
                    norm_x,
                    norm_y,
                } => {
                    ev.action_kind = NN_INPUT_SCROLL;
                    ev.delta_x = *delta_x;
                    ev.delta_y = *delta_y;
                    ev.norm_x = *norm_x;
                    ev.norm_y = *norm_y;
                }
                InputAction::ImeCommit { utf8 } => {
                    ev.action_kind = NN_INPUT_IME_COMMIT;
                    if let Ok(cs) = CString::new(utf8.as_str()) {
                        ev.utf8_text = cs.as_ptr();
                        c_text = Some(cs);
                    }
                }
            }
            f(self.cb.user_ctx, &ev);
            drop(c_text);
        }
    }

    fn on_release_keys(&self, scancodes: &[u32]) {
        if let Some(f) = self.cb.on_release_keys {
            f(self.cb.user_ctx, scancodes.as_ptr(), scancodes.len());
        }
    }

    fn on_clipboard_text(&self, text_utf8: &str) {
        if let Some(f) = self.cb.on_clipboard_text {
            if let Ok(cs) = CString::new(text_utf8) {
                f(self.cb.user_ctx, cs.as_ptr());
            }
        }
    }

    fn on_bitrate_target(&self, bitrate_bps: u32, fec_redundancy_pct: u8) {
        if let Some(f) = self.cb.on_bitrate_target {
            f(self.cb.user_ctx, bitrate_bps, fec_redundancy_pct);
        }
    }

    fn on_file_received(&self, info: &ReceivedFileInfo) {
        let extra = *self.extra.lock().unwrap_or_else(|e| e.into_inner());
        extra.invoke_file(info);
    }

    fn on_get_display_modes(&self, display_index: u32) -> DisplayModesInfo {
        let extra = *self.extra.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = extra.get_display_modes_fn {
            let mut buf = vec![0u8; 32 * 1024];
            let n = f(
                extra.display_ctx as *mut c_void,
                display_index,
                buf.as_mut_ptr() as *mut c_char,
                buf.len(),
            );
            if n > 0 && n <= buf.len() {
                if let Ok(info) = serde_json::from_slice::<DisplayModesInfo>(&buf[..n]) {
                    return info;
                }
            }
        }
        DisplayModesInfo {
            display_index,
            supported: false,
            ..Default::default()
        }
    }

    fn on_set_display_mode(
        &self,
        display_index: u32,
        width: u32,
        height: u32,
        refresh_hz: u32,
        restore_on_disconnect: bool,
    ) -> crate::error::Result<DisplayModesInfo> {
        let extra = *self.extra.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = extra.set_display_mode_fn {
            let mut buf = vec![0u8; 32 * 1024];
            let rc = f(
                extra.display_ctx as *mut c_void,
                display_index,
                width,
                height,
                refresh_hz,
                restore_on_disconnect,
                buf.as_mut_ptr() as *mut c_char,
                buf.len(),
            );
            if rc > 0 && (rc as usize) <= buf.len() {
                if let Ok(info) = serde_json::from_slice::<DisplayModesInfo>(&buf[..(rc as usize)])
                {
                    return Ok(info);
                }
            }
            return Err(crate::error::NnError::Protocol(
                "Host 切换分辨率失败".into(),
            ));
        }
        Err(crate::error::NnError::Protocol(format!(
            "当前 Host 未注册显示器 {display_index} 分辨率切换回调"
        )))
    }

    fn on_set_stream_preferences(&self, prefs: StreamPreferences) {
        let extra = *self.extra.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = extra.set_stream_prefs_fn {
            f(
                extra.display_ctx as *mut c_void,
                prefs.max_fps,
                prefs.max_bitrate_mbps,
                prefs.show_remote_cursor,
            );
        }
    }

    fn on_session_disconnected(&self) {
        let extra = *self.extra.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = extra.session_disconnected_fn {
            f(extra.display_ctx as *mut c_void);
        }
    }
}

pub struct NnRuntimeHandle {
    rt: Arc<Runtime>,
}

pub struct NnHostHandle {
    rt: Arc<Runtime>,
    data_dir: PathBuf,
    endpoint: Option<NnEndpoint>,
    endpoint_id_str: String,
    state: Arc<Mutex<HostState>>,
    video_tx: crate::VideoPublisher,
    audio_tx: tokio::sync::broadcast::Sender<Arc<AudioPacket>>,
    extra_cb: Arc<std::sync::Mutex<ExtraCallbacks>>,
    accept_task: JoinHandle<()>,
}

pub struct NnControllerHandle {
    rt: Arc<Runtime>,
    endpoint: Option<NnEndpoint>,
    session: Arc<Mutex<ControllerSession>>,
    callback_gate: Arc<std::sync::RwLock<bool>>,
    fast_input: FastInputSender,
    session_epoch: u64,
    extra_cb: Arc<std::sync::Mutex<ExtraCallbacks>>,
    rx_task: JoinHandle<()>,
    addr_refresh_task: Option<JoinHandle<()>>,
}

fn persist_observed_host_addrs(
    dir: &std::path::Path,
    host_id: EndpointId,
    direct: &[std::net::SocketAddr],
    relays: &[String],
) {
    if direct.is_empty() && relays.is_empty() {
        return;
    }
    if let Ok(mut trust) = TrustStore::load_or_default(dir) {
        if trust.refresh_known_host_addrs(host_id, direct, relays) {
            let _ = trust.save(dir);
        }
    }
}

/// 连接建立 2.5s 后再采集一次 `conn.paths()`，确保从 Relay 升级为直连 IP 后自动刷新 `trust-store.json`。
fn spawn_post_connect_addr_refresh(
    rt: &Arc<Runtime>,
    dir: PathBuf,
    host_id: EndpointId,
    session: Arc<Mutex<ControllerSession>>,
) -> JoinHandle<()> {
    rt.spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
        let (direct, relays) = {
            let guard = session.lock().await;
            (guard.observed_direct_addrs(), guard.observed_relay_urls())
        };
        persist_observed_host_addrs(&dir, host_id, &direct, &relays);
    })
}

fn cstr_to_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .ok()
        .map(ToOwned::to_owned)
}

fn parse_policy(code: u8, relay_url: Option<String>) -> Option<NetworkPolicy> {
    match code {
        NN_POLICY_TAILNET_ONLY => Some(NetworkPolicy::TailnetOnly),
        NN_POLICY_LAN_AND_TAILNET => Some(NetworkPolicy::LanAndTailnet),
        NN_POLICY_ALLOW_SELF_HOSTED_WAN => {
            let relays = relay_url
                .filter(|s| !s.trim().is_empty())
                .into_iter()
                .collect();
            Some(NetworkPolicy::AllowSelfHostedWan { relay_urls: relays })
        }
        NN_POLICY_LOOPBACK_ONLY => Some(NetworkPolicy::LoopbackOnly),
        NN_POLICY_PUBLIC_P2P => Some(NetworkPolicy::PublicP2P),
        NN_POLICY_AUTO => Some(NetworkPolicy::Auto),
        NN_POLICY_LAN_ONLY => Some(NetworkPolicy::LanOnly),
        _ => None,
    }
}

fn into_c_string(s: String) -> *mut c_char {
    CString::new(s)
        .map(CString::into_raw)
        .unwrap_or(ptr::null_mut())
}

fn ffi_guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

fn spawn_controller_uni_rx(
    rt: &Arc<Runtime>,
    session: &Arc<Mutex<ControllerSession>>,
    callback_gate: Arc<std::sync::RwLock<bool>>,
    send_cb: SendControllerCb,
    extra_cb: Arc<std::sync::Mutex<ExtraCallbacks>>,
) -> JoinHandle<()> {
    let video_gate = callback_gate.clone();
    let guard = session
        .try_lock()
        .expect("receiver created before controller is published");
    let conn_rx = guard.conn.clone();
    let receiver = guard.video_receiver(move |au| {
        let live = video_gate.read().unwrap();
        if !*live {
            return false;
        }
        let hdr = NnVideoFrameHeaderC {
            window_epoch: au.window_epoch,
            geometry_epoch: au.geometry_epoch,
            codec_config_gen: au.codec_config_gen,
            segment_id: au.segment_id,
            frame_seq: au.frame_seq,
            pts_us: au.pts_us,
            codec: au.codec as u8,
            kind: au.kind as u8,
            coded_width: au.coded_width,
            coded_height: au.coded_height,
            visible_width: au.visible_width,
            visible_height: au.visible_height,
        };
        send_cb.invoke_video(&hdr, &au.payload);
        true
    });
    drop(guard);
    let session_weak = Arc::downgrade(session);
    let downloads_dir = default_downloads_dir();
    rt.spawn(async move {
        let conn_uni = conn_rx.clone();
        let hub_uni = receiver.clone();
        let sess_ctrl = session_weak.clone();
        let uni_loop = async move {
            while let Ok(mut stream) = conn_uni.accept_uni().await {
                let h = hub_uni.clone();
                let gate = callback_gate.clone();
                let cb = send_cb;
                let extra = Arc::clone(&extra_cb);
                let dl_dir = downloads_dir.clone();
                let sess_for_color = sess_ctrl.clone();
                tokio::spawn(async move {
                    let Ok(kind) = read_stream_kind(&mut stream).await else {
                        return;
                    };
                    match kind {
                        StreamKind::VideoSegment => h.receive_stream(&mut stream).await,
                        StreamKind::Audio => {
                            while let Ok(Some(pkt)) = read_audio_packet(&mut stream).await {
                                if let Ok(pcm) = pkt.decode_to_pcm() {
                                    let snap = *extra.lock().unwrap_or_else(|e| e.into_inner());
                                    let live = gate.read().unwrap();
                                    if !*live {
                                        return;
                                    }
                                    snap.invoke_audio(
                                        pkt.pts_us,
                                        pkt.sample_rate,
                                        pkt.channels,
                                        &pcm,
                                    );
                                }
                            }
                        }
                        StreamKind::Bulk => {
                            if let Ok(info) = receive_file_stream(&mut stream, &dl_dir).await {
                                let snap = *extra.lock().unwrap_or_else(|e| e.into_inner());
                                let live = gate.read().unwrap();
                                if !*live {
                                    return;
                                }
                                snap.invoke_file(&info);
                            }
                        }
                        StreamKind::Control => {
                            while let Ok(msg) = read_control_msg(&mut stream).await {
                                match msg {
                                    ControlMsg::ClipboardInline { text_utf8, .. } => {
                                        let live = gate.read().unwrap();
                                        if !*live {
                                            return;
                                        }
                                        cb.invoke_clipboard(&text_utf8);
                                    }
                                    ControlMsg::CursorShape(update) => {
                                        let live = gate.read().unwrap();
                                        if !*live {
                                            return;
                                        }
                                        cb.invoke_cursor(&update);
                                    }
                                    ControlMsg::VideoColorState {
                                        window_epoch,
                                        codec_config_gen,
                                        color_space,
                                        max_luminance_nits,
                                        sdr_white_nits,
                                    } => {
                                        if !*gate.read().unwrap() {
                                            return;
                                        }
                                        if let Some(sess) = sess_for_color.upgrade() {
                                            sess.lock().await.apply_video_color_state(
                                                window_epoch,
                                                codec_config_gen,
                                                color_space,
                                                max_luminance_nits,
                                                sdr_white_nits,
                                            );
                                        }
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
                                        if !*gate.read().unwrap() {
                                            return;
                                        }
                                        if let Some(sess) = sess_for_color.upgrade() {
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

        let fec_loop = receiver.run(conn_rx, session_weak);
        tokio::select! {
            _ = uni_loop => {}
            _ = fec_loop => {}
        }
    })
}

#[no_mangle]
pub extern "C" fn nn_runtime_create() -> *mut NnRuntimeHandle {
    ffi_guard(ptr::null_mut(), || {
        let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("nn-core-rt")
            .build()
        else {
            return ptr::null_mut();
        };
        Box::into_raw(Box::new(NnRuntimeHandle { rt: Arc::new(rt) }))
    })
}

/// # Safety
/// `rt` 必须是由 `nn_runtime_create` 返回的有效指针或空指针，且不可重复释放。
#[no_mangle]
pub unsafe extern "C" fn nn_runtime_destroy(rt: *mut NnRuntimeHandle) {
    ffi_guard((), || {
        if !rt.is_null() {
            drop(unsafe { Box::from_raw(rt) });
            nn_video_trace::flush();
        }
    });
}

/// # Safety
/// `ptr` 必须是由本库 FFI 返回的 C 字符串指针或空指针。
#[no_mangle]
pub unsafe extern "C" fn nn_string_free(ptr: *mut c_char) {
    ffi_guard((), || {
        if !ptr.is_null() {
            drop(unsafe { CString::from_raw(ptr) });
        }
    });
}

/// # Safety
/// `data_dir` 必须为有效 C 字符串指针。
#[no_mangle]
pub unsafe extern "C" fn nn_known_hosts_json(data_dir: *const c_char) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(dir_str) = cstr_to_string(data_dir) else {
            return ptr::null_mut();
        };
        let Ok(store) = TrustStore::load_or_default(&PathBuf::from(dir_str)) else {
            return ptr::null_mut();
        };
        let hosts: Vec<_> = store.known_hosts().cloned().collect();
        serde_json::to_string(&hosts)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// 调用方必须保证 `rt`、`data_dir` 为有效指针，且 `callbacks.user_ctx` 在 `nn_host_stop` 前保持存活。
#[no_mangle]
pub unsafe extern "C" fn nn_host_start(
    rt: *mut NnRuntimeHandle,
    data_dir: *const c_char,
    policy_code: u8,
    relay_url_or_null: *const c_char,
    support_hevc_8bit: bool,
    callbacks: NnHostCallbacksC,
) -> *mut NnHostHandle {
    unsafe {
        nn_host_start_with_port(
            rt,
            data_dir,
            policy_code,
            relay_url_or_null,
            support_hevc_8bit,
            0,
            callbacks,
        )
    }
}

/// # Safety
/// 与 `nn_host_start` 相同，额外支持可选固定 UDP 监听端口（`udp_port = 0` 表示自动分配）。
#[no_mangle]
pub unsafe extern "C" fn nn_host_start_with_port(
    rt: *mut NnRuntimeHandle,
    data_dir: *const c_char,
    policy_code: u8,
    relay_url_or_null: *const c_char,
    support_hevc_8bit: bool,
    udp_port: u16,
    callbacks: NnHostCallbacksC,
) -> *mut NnHostHandle {
    ffi_guard(ptr::null_mut(), || {
        let Some(rt_ref) = (unsafe { rt.as_ref() }) else {
            return ptr::null_mut();
        };
        let Some(dir_str) = cstr_to_string(data_dir) else {
            return ptr::null_mut();
        };
        let Some(policy) = parse_policy(policy_code, cstr_to_string(relay_url_or_null)) else {
            return ptr::null_mut();
        };
        let dir = PathBuf::from(dir_str);
        let Ok(identity) = DeviceIdentity::load_or_create(&dir) else {
            return ptr::null_mut();
        };
        let Ok(trust) = TrustStore::load_or_default(&dir) else {
            return ptr::null_mut();
        };
        let rt_arc = Arc::clone(&rt_ref.rt);

        let Ok(ep) = rt_arc.block_on(NnEndpoint::bind_host(&identity, policy, udp_port)) else {
            return ptr::null_mut();
        };
        let endpoint_id_str = ep.id().to_string();
        let mut host_state = HostState::new(ep.id(), trust);
        host_state.host_capabilities = CodecCapabilities {
            h264_8bit: true,
            hevc_8bit_main: support_hevc_8bit,
            hevc_10bit_main10: false,
            max_width: 3840,
            max_height: 2160,
            max_fps: 60,
            ..Default::default()
        };
        let extra_cb = Arc::new(std::sync::Mutex::new(ExtraCallbacks::default()));
        host_state.hooks = Some(Arc::new(CBridgeHostHooks {
            cb: callbacks,
            extra: Arc::clone(&extra_cb),
            video_v2: None,
        }));
        host_state.trust_save_dir = Some(dir.clone());

        let video_tx = host_state.video_sender();
        let audio_tx = host_state.audio_sender();
        let state = Arc::new(Mutex::new(host_state));
        let ep_accept = ep.endpoint().clone();
        let st_accept = Arc::clone(&state);
        let save_dir = dir.clone();

        let accept_task = rt_arc.spawn(async move {
            while let Some(incoming) = ep_accept.accept().await {
                let st = Arc::clone(&st_accept);
                let d = save_dir.clone();
                tokio::spawn(async move {
                    if let Ok(conn) = incoming.await {
                        if handle_host_connection(conn, Arc::clone(&st)).await.is_ok() {
                            let snapshot = st.lock().await.trust.clone();
                            let _ = snapshot.save(&d);
                        }
                    }
                });
            }
        });

        Box::into_raw(Box::new(NnHostHandle {
            rt: rt_arc,
            data_dir: dir,
            endpoint: Some(ep),
            endpoint_id_str,
            state,
            video_tx,
            audio_tx,
            extra_cb,
            accept_task,
        }))
    })
}

/// # Safety
/// `host` 必须是由 `nn_host_start` 返回的有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_host_endpoint_id(host: *const NnHostHandle) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(h) = (unsafe { host.as_ref() }) else {
            return ptr::null_mut();
        };
        into_c_string(h.endpoint_id_str.clone())
    })
}

/// # Safety
/// `host` 必须是由 `nn_host_start` 返回的有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_host_issue_ticket(
    host: *mut NnHostHandle,
    ttl_secs: u64,
    read_only: bool,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(h) = (unsafe { host.as_ref() }) else {
            return ptr::null_mut();
        };
        let Some(ep) = h.endpoint.as_ref() else {
            return ptr::null_mut();
        };
        let perms = if read_only {
            PermissionMask::READ_ONLY
        } else {
            PermissionMask::FULL_CONTROL
        };
        let Ok(ticket) = ep.issue_ticket(ttl_secs, perms) else {
            return ptr::null_mut();
        };
        let Ok(encoded) = ticket.encode() else {
            return ptr::null_mut();
        };
        h.rt.block_on(async {
            h.state.lock().await.tickets.replace_active(ticket);
        });
        into_c_string(encoded)
    })
}

/// # Safety
/// `host` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_host_authorized_controllers_json(
    host: *mut NnHostHandle,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(h) = (unsafe { host.as_ref() }) else {
            return ptr::null_mut();
        };
        let list: Vec<_> = h.rt.block_on(async {
            h.state
                .lock()
                .await
                .trust
                .authorized_controllers()
                .cloned()
                .collect()
        });
        serde_json::to_string(&list)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// `host` 与 `controller_id` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_host_revoke_controller(
    host: *mut NnHostHandle,
    controller_id: *const c_char,
) -> i32 {
    ffi_guard(-99, || {
        let Some(h) = (unsafe { host.as_ref() }) else {
            return -1;
        };
        let Some(id_str) = cstr_to_string(controller_id) else {
            return -2;
        };
        let Ok(ctrl_id) = id_str.parse::<EndpointId>() else {
            return -3;
        };
        let revoked = h.rt.block_on(async {
            let mut guard = h.state.lock().await;
            let ok = guard.revoke_controller(&ctrl_id);
            if ok {
                let _ = guard.trust.save(&h.data_dir);
            }
            ok
        });
        if revoked { 0 } else { 1 }
    })
}

/// # Safety
/// `host` 与 `windows_json` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_host_update_windows_json(
    host: *mut NnHostHandle,
    windows_json: *const c_char,
) -> i32 {
    ffi_guard(-99, || {
        let Some(h) = (unsafe { host.as_ref() }) else {
            return -1;
        };
        let Some(raw) = cstr_to_string(windows_json) else {
            return -2;
        };
        let Ok(windows) = serde_json::from_str::<Vec<WindowNode>>(&raw) else {
            return -3;
        };
        h.rt.block_on(async {
            h.state.lock().await.update_windows(windows);
        });
        0
    })
}

/// # Safety
/// `host` 与 `text_utf8` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_host_send_clipboard_text(
    host: *mut NnHostHandle,
    text_utf8: *const c_char,
) -> i32 {
    ffi_guard(-99, || {
        let Some(h) = (unsafe { host.as_ref() }) else {
            return -1;
        };
        let Some(text) = cstr_to_string(text_utf8) else {
            return -2;
        };
        h.rt.block_on(async { h.state.lock().await.publish_clipboard_text(text) }) as i32
    })
}

/// # Safety
/// `host` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_host_send_cursor_shape(
    host: *mut NnHostHandle,
    shape_code: u8,
    visible: bool,
    captured_in_video: bool,
) -> i32 {
    ffi_guard(-99, || {
        let Some(h) = (unsafe { host.as_ref() }) else {
            return -1;
        };
        let shape = match shape_code {
            NN_CURSOR_IBEAM => SystemCursorShape::IBeam,
            NN_CURSOR_POINTER => SystemCursorShape::Pointer,
            NN_CURSOR_RESIZE_EW => SystemCursorShape::ResizeEW,
            NN_CURSOR_RESIZE_NS => SystemCursorShape::ResizeNS,
            NN_CURSOR_CROSSHAIR => SystemCursorShape::Crosshair,
            _ => SystemCursorShape::Arrow,
        };
        let update = CursorShapeUpdate {
            shape_version: crate::identity::now_unix_secs(),
            visible,
            hotspot_x: 0,
            hotspot_y: 0,
            shape,
            captured_in_video,
        };
        h.rt.block_on(async { h.state.lock().await.publish_cursor_shape(update) }) as i32
    })
}

/// # Safety
/// `data` 在本函数返回前已同步拷贝进 `Bytes`（绝不跨异步留存调用方裸指针）。
#[no_mangle]
pub unsafe extern "C" fn nn_host_push_video_frame(
    host: *mut NnHostHandle,
    header: *const NnVideoFrameHeaderC,
    data: *const u8,
    len: usize,
) -> i32 {
    ffi_guard(-99, || {
        let Some(h) = (unsafe { host.as_ref() }) else {
            return -1;
        };
        let Some(hdr) = (unsafe { header.as_ref() }) else {
            return -2;
        };
        if data.is_null() || len == 0 {
            return -3;
        }
        let Ok(codec) = VideoCodec::from_u8(hdr.codec) else {
            return -4;
        };
        let Ok(kind) = FrameKind::from_u8(hdr.kind) else {
            return -5;
        };
        let slice = unsafe { std::slice::from_raw_parts(data, len) };
        let au = Arc::new(EncodedAccessUnit {
            window_epoch: hdr.window_epoch,
            geometry_epoch: hdr.geometry_epoch,
            codec_config_gen: hdr.codec_config_gen,
            segment_id: hdr.segment_id,
            frame_seq: hdr.frame_seq,
            pts_us: hdr.pts_us,
            codec,
            kind,
            coded_width: hdr.coded_width,
            coded_height: hdr.coded_height,
            visible_width: hdr.visible_width,
            visible_height: hdr.visible_height,
            payload: Bytes::copy_from_slice(slice),
        });
        // 100% 无锁视频帧广播：不再抢占 Mutex<HostState> 或 block_on，杜绝与磁盘落盘/控制面竞争
        let receivers = h.video_tx.send(au);
        receivers as i32
    })
}

/// # Safety
/// `host` 必须是由 `nn_host_start` 返回的有效指针或空指针，且不可重复释放。
#[no_mangle]
pub unsafe extern "C" fn nn_host_stop(host: *mut NnHostHandle) {
    ffi_guard((), || {
        if host.is_null() {
            return;
        }
        let mut h = unsafe { Box::from_raw(host) };
        h.accept_task.abort();
        if let Some(ep) = h.endpoint.take() {
            h.rt.block_on(ep.close());
        }
    });
}

/// # Safety
/// 调用方必须保证 `rt`、`data_dir`、`ticket_str`、`client_label` 为有效指针。
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn nn_controller_connect_ticket(
    rt: *mut NnRuntimeHandle,
    data_dir: *const c_char,
    policy_code: u8,
    relay_url_or_null: *const c_char,
    ticket_str: *const c_char,
    client_label: *const c_char,
    support_hevc_8bit: bool,
    callbacks: NnControllerCallbacksC,
) -> *mut NnControllerHandle {
    ffi_guard(ptr::null_mut(), || {
        let Some(rt_ref) = (unsafe { rt.as_ref() }) else {
            return ptr::null_mut();
        };
        let Some(dir_str) = cstr_to_string(data_dir) else {
            return ptr::null_mut();
        };
        let Some(raw_ticket) = cstr_to_string(ticket_str) else {
            return ptr::null_mut();
        };
        let label = cstr_to_string(client_label).unwrap_or_else(|| "macos-controller".into());
        let Some(policy) = parse_policy(policy_code, cstr_to_string(relay_url_or_null)) else {
            return ptr::null_mut();
        };
        let dir = PathBuf::from(dir_str);
        let Ok(identity) = DeviceIdentity::load_or_create(&dir) else {
            return ptr::null_mut();
        };
        let Ok(mut trust) = TrustStore::load_or_default(&dir) else {
            return ptr::null_mut();
        };
        let Ok(ticket) = PairingTicket::decode(&raw_ticket) else {
            return ptr::null_mut();
        };

        let rt_arc = Arc::clone(&rt_ref.rt);
        let res = rt_arc.block_on(async {
            let ep = NnEndpoint::bind(&identity, policy)
                .await?
                .with_decoder(CodecCapabilities {
                    hevc_8bit_main: support_hevc_8bit,
                    ..Default::default()
                });
            let session = ControllerSession::connect_with_ticket(
                &ep,
                &ticket,
                label,
                PermissionMask::FULL_CONTROL,
            )
            .await?;
            Ok::<_, crate::NnError>((ep, session))
        });

        let Ok((ep, session)) = res else {
            return ptr::null_mut();
        };

        // 配对成功后自动写入出站 known_remote_hosts，供后续 1-click 免票据重连，并合并实测直连地址
        let paired_host_id = ticket.host_endpoint_id().ok();
        if let Some(host_id) = paired_host_id {
            trust.upsert_known_host(
                host_id,
                format!("Host {}", &host_id.to_string()[..8]),
                ticket.direct_addrs,
                ticket.relay_urls,
            );
            let observed_direct = session.observed_direct_addrs();
            let observed_relays = session.observed_relay_urls();
            trust.refresh_known_host_addrs(host_id, &observed_direct, &observed_relays);
            let _ = trust.save(&dir);
        }

        let session_epoch = session.session_epoch;
        let fast_input = {
            let _enter = rt_arc.enter();
            session.create_fast_input_sender()
        };
        let extra_cb = Arc::new(std::sync::Mutex::new(ExtraCallbacks::default()));
        let session = Arc::new(Mutex::new(session));
        let callback_gate = Arc::new(std::sync::RwLock::new(true));
        let rx_task = spawn_controller_uni_rx(
            &rt_arc,
            &session,
            callback_gate.clone(),
            SendControllerCb(callbacks),
            Arc::clone(&extra_cb),
        );
        let addr_refresh_task = paired_host_id.map(|hid| {
            spawn_post_connect_addr_refresh(&rt_arc, dir, hid, Arc::clone(&session))
        });

        Box::into_raw(Box::new(NnControllerHandle {
            rt: rt_arc,
            endpoint: Some(ep),
            session,
            callback_gate,
            fast_input,
            session_epoch,
            extra_cb,
            rx_task,
            addr_refresh_task,
        }))
    })
}

/// # Safety
/// 调用方必须保证 `rt`、`data_dir`、`host_endpoint_id` 为有效指针。
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn nn_controller_connect_persisted(
    rt: *mut NnRuntimeHandle,
    data_dir: *const c_char,
    policy_code: u8,
    relay_url_or_null: *const c_char,
    host_endpoint_id: *const c_char,
    client_label: *const c_char,
    support_hevc_8bit: bool,
    callbacks: NnControllerCallbacksC,
) -> *mut NnControllerHandle {
    ffi_guard(ptr::null_mut(), || {
        let Some(rt_ref) = (unsafe { rt.as_ref() }) else {
            return ptr::null_mut();
        };
        let Some(dir_str) = cstr_to_string(data_dir) else {
            return ptr::null_mut();
        };
        let Some(host_str) = cstr_to_string(host_endpoint_id) else {
            return ptr::null_mut();
        };
        let Ok(host_id) = host_str.parse::<EndpointId>() else {
            return ptr::null_mut();
        };
        let label = cstr_to_string(client_label).unwrap_or_else(|| "macos-controller".into());
        let relay_opt = cstr_to_string(relay_url_or_null);
        let Some(policy) = parse_policy(policy_code, relay_opt.clone()) else {
            return ptr::null_mut();
        };
        let dir = PathBuf::from(dir_str);
        let Ok(identity) = DeviceIdentity::load_or_create(&dir) else {
            return ptr::null_mut();
        };
        let Ok(trust) = TrustStore::load_or_default(&dir) else {
            return ptr::null_mut();
        };
        let Some(known) = trust.get_known_host(&host_id) else {
            return ptr::null_mut();
        };

        let mut target = EndpointAddr::new(host_id);
        for a in &known.direct_addrs {
            target = target.with_ip_addr(*a);
        }
        for r in &known.relay_urls {
            if let Ok(u) = r.parse() {
                target = target.with_relay_url(u);
            }
        }
        if let Some(extra_relay) = relay_opt {
            if let Ok(u) = extra_relay.parse() {
                target = target.with_relay_url(u);
            }
        }

        let rt_arc = Arc::clone(&rt_ref.rt);
        let res = rt_arc.block_on(async {
            let ep = NnEndpoint::bind(&identity, policy)
                .await?
                .with_decoder(CodecCapabilities {
                    hevc_8bit_main: support_hevc_8bit,
                    ..Default::default()
                });
            let session = ControllerSession::connect_persisted(
                &ep,
                &target,
                label,
                PermissionMask::FULL_CONTROL,
            )
            .await?;
            Ok::<_, crate::NnError>((ep, session))
        });

        let Ok((ep, session)) = res else {
            return ptr::null_mut();
        };
        let observed_direct = session.observed_direct_addrs();
        let observed_relays = session.observed_relay_urls();
        persist_observed_host_addrs(&dir, host_id, &observed_direct, &observed_relays);

        let session_epoch = session.session_epoch;
        let fast_input = {
            let _enter = rt_arc.enter();
            session.create_fast_input_sender()
        };
        let extra_cb = Arc::new(std::sync::Mutex::new(ExtraCallbacks::default()));
        let session = Arc::new(Mutex::new(session));
        let callback_gate = Arc::new(std::sync::RwLock::new(true));
        let rx_task = spawn_controller_uni_rx(
            &rt_arc,
            &session,
            callback_gate.clone(),
            SendControllerCb(callbacks),
            Arc::clone(&extra_cb),
        );
        let addr_refresh_task = Some(spawn_post_connect_addr_refresh(
            &rt_arc,
            dir,
            host_id,
            Arc::clone(&session),
        ));

        Box::into_raw(Box::new(NnControllerHandle {
            rt: rt_arc,
            endpoint: Some(ep),
            session,
            callback_gate,
            fast_input,
            session_epoch,
            extra_cb,
            rx_task,
            addr_refresh_task,
        }))
    })
}

/// # Safety
/// `ctrl` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_session_epoch(ctrl: *const NnControllerHandle) -> u64 {
    ffi_guard(0, || unsafe { ctrl.as_ref() }.map_or(0, |c| c.session_epoch))
}

/// 顺序主动探测目标主机的各条独立通道（局域网 / Tailscale / 公网 P2P / 自建中继）真实吞吐与空载/满载延迟，
/// 区分「低延迟低带宽」受限链路并给出综合最优通道推荐。返回 `ChannelProbeReport` JSON（由 `nn_string_free` 释放）。
///
/// # Safety
/// `rt`、`data_dir`、`host_id_hex`、`client_label` 必须为有效指针，`relay_url` 可为空指针。
#[no_mangle]
pub unsafe extern "C" fn nn_probe_channels_json(
    rt: *mut NnRuntimeHandle,
    data_dir: *const c_char,
    host_id_hex: *const c_char,
    relay_url: *const c_char,
    client_label: *const c_char,
    high_spec_target: std::ffi::c_int,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(rt_handle) = (unsafe { rt.as_ref() }) else {
            return ptr::null_mut();
        };
        let Some(dir_str) = cstr_to_string(data_dir) else {
            return ptr::null_mut();
        };
        let Some(host_hex) = cstr_to_string(host_id_hex) else {
            return ptr::null_mut();
        };
        let Ok(host_id) = host_hex.parse::<EndpointId>() else {
            return ptr::null_mut();
        };
        let relay = cstr_to_string(relay_url).filter(|s| !s.trim().is_empty());
        let label = cstr_to_string(client_label).unwrap_or_else(|| "nn-probe".into());
        let dir = PathBuf::from(dir_str);
        let Ok(identity) = DeviceIdentity::load_or_create(&dir) else {
            return ptr::null_mut();
        };
        let Ok(mut trust) = TrustStore::load_or_default(&dir) else {
            return ptr::null_mut();
        };
        let caps = CodecCapabilities {
            h264_8bit: true,
            hevc_8bit_main: true,
            hevc_10bit_main10: true,
            max_width: 3840,
            max_height: 2160,
            max_fps: if high_spec_target != 0 { 144 } else { 60 },
            hevc_8bit_444: high_spec_target != 0,
            hevc_10bit_444: high_spec_target != 0,
            hdr10_pq: high_spec_target != 0,
            max_bitrate_mbps: 500,
            max_fps_444: 0,
            max_fps_hdr10: 0,
        };
        let report = rt_handle.rt.block_on(crate::channel_probe::probe_channels_for_host(
            &identity,
            &trust,
            host_id,
            relay.as_deref(),
            &label,
            &caps,
            high_spec_target != 0,
        ));
        // 将本轮实测可达的直连地址按评分降序提前写入 trust-store，淘汰失活的旧内网 IP 优先级
        let mut verified_direct: Vec<(f64, std::net::SocketAddr)> = report
            .channels
            .iter()
            .filter(|c| c.reachable && !c.is_relay)
            .filter_map(|c| {
                c.remote_addr
                    .strip_prefix("ip:")
                    .and_then(|s| s.parse::<std::net::SocketAddr>().ok())
                    .map(|sock| (c.score, sock))
            })
            .collect();
        verified_direct.sort_by(|a, b| b.0.total_cmp(&a.0));
        let ordered_addrs: Vec<std::net::SocketAddr> =
            verified_direct.into_iter().map(|(_, s)| s).collect();
        if !ordered_addrs.is_empty() && trust.refresh_known_host_addrs(host_id, &ordered_addrs, &[])
        {
            let _ = trust.save(&dir);
        }
        serde_json::to_string(&report)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// `ctrl` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_paths_json(ctrl: *mut NnControllerHandle) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return ptr::null_mut();
        };
        let paths = c.rt.block_on(async { c.session.lock().await.paths() });
        serde_json::to_string(&paths)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// `host` 必须为有效指针；返回字符串由调用方通过 `nn_string_free` 释放。
#[no_mangle]
pub unsafe extern "C" fn nn_host_network_diagnostics_json(
    host: *const NnHostHandle,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(h) = (unsafe { host.as_ref() }) else {
            return ptr::null_mut();
        };
        let Some(ep) = h.endpoint.as_ref() else {
            return ptr::null_mut();
        };
        let diag = ep.nat_diagnostics(None);
        serde_json::to_string(&diag)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// `ctrl` 必须为有效指针；返回字符串由调用方通过 `nn_string_free` 释放。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_network_diagnostics_json(
    ctrl: *mut NnControllerHandle,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return ptr::null_mut();
        };
        let Some(ep) = c.endpoint.as_ref() else {
            return ptr::null_mut();
        };
        let paths = c.rt.block_on(async { c.session.lock().await.paths() });
        let diag = ep.nat_diagnostics(Some(&paths));
        serde_json::to_string(&diag)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// `ctrl` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_list_windows_json(
    ctrl: *mut NnControllerHandle,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return ptr::null_mut();
        };
        let Ok(windows) = c
            .rt
            .block_on(async { c.session.lock().await.list_windows().await })
        else {
            return ptr::null_mut();
        };
        serde_json::to_string(&windows)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// `ctrl` 与可选输出指针必须有效或为空。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_subscribe_target(
    ctrl: *mut NnControllerHandle,
    scope_kind: u8,
    target_id: u64,
    preferred_codec: u8,
    out_window_epoch: *mut u64,
    out_geometry_epoch: *mut u64,
    out_negotiated_codec: *mut u8,
) -> i32 {
    ffi_guard(-99, || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return -1;
        };
        let scope = match scope_kind {
            NN_SCOPE_SINGLE_WINDOW => ShareScope::SingleWindow {
                window_id: target_id,
            },
            NN_SCOPE_AUTHORIZED_APP => ShareScope::AuthorizedApp {
                app_pid: target_id as u32,
            },
            NN_SCOPE_DISPLAY => ShareScope::Display {
                display_id: target_id as u32,
            },
            _ => return -2,
        };
        let pref = if preferred_codec == 0 {
            None
        } else {
            VideoCodec::from_u8(preferred_codec).ok()
        };
        let Ok((w_ep, g_ep, profile)) = c
            .rt
            .block_on(async { c.session.lock().await.subscribe_target(scope, pref).await })
        else {
            return -3;
        };
        if !out_window_epoch.is_null() {
            unsafe { *out_window_epoch = w_ep };
        }
        if !out_geometry_epoch.is_null() {
            unsafe { *out_geometry_epoch = g_ep };
        }
        if !out_negotiated_codec.is_null() {
            unsafe { *out_negotiated_codec = profile.codec as u8 };
        }
        0
    })
}

/// # Safety
/// `ctrl` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_unsubscribe_target(
    ctrl: *mut NnControllerHandle,
    window_epoch: u64,
) -> i32 {
    ffi_guard(-99, || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return -1;
        };
        match c
            .rt
            .block_on(async { c.session.lock().await.unsubscribe_target(window_epoch).await })
        {
            Ok(()) => 0,
            Err(_) => -2,
        }
    })
}

/// # Safety
/// `ctrl` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_request_resize(
    ctrl: *mut NnControllerHandle,
    request_id: u64,
    window_epoch: u64,
    logical_w: u32,
    logical_h: u32,
) -> i32 {
    ffi_guard(-99, || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return -1;
        };
        match c.rt.block_on(async {
            c.session
                .lock()
                .await
                .request_resize(request_id, window_epoch, logical_w, logical_h)
                .await
        }) {
            Ok(_) => 0,
            Err(_) => -2,
        }
    })
}

/// # Safety
/// `ctrl` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_request_keyframe(
    ctrl: *mut NnControllerHandle,
    window_epoch: u64,
    due_to_congestion: bool,
) -> i32 {
    ffi_guard(-99, || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return -1;
        };
        match c.rt.block_on(async {
            c.session
                .lock()
                .await
                .request_keyframe(window_epoch, due_to_congestion)
                .await
        }) {
            Ok(()) => 0,
            Err(_) => -2,
        }
    })
}

/// # Safety
/// `ctrl` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_acquire_input_lease(
    ctrl: *mut NnControllerHandle,
    ttl_ms: u64,
) -> i32 {
    ffi_guard(-99, || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return -1;
        };
        match c
            .rt
            .block_on(async { c.session.lock().await.acquire_input_lease(ttl_ms).await })
        {
            Ok(_) => 0,
            Err(_) => -2,
        }
    })
}

/// # Safety
/// `ctrl` 与 `event` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_send_input(
    ctrl: *mut NnControllerHandle,
    event: *const NnInputEventC,
) -> i32 {
    ffi_guard(-99, || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return -1;
        };
        let Some(ev) = (unsafe { event.as_ref() }) else {
            return -2;
        };
        let action = match ev.action_kind {
            NN_INPUT_KEY_DOWN => InputAction::KeyDown {
                scancode: ev.scancode,
            },
            NN_INPUT_KEY_UP => InputAction::KeyUp {
                scancode: ev.scancode,
            },
            NN_INPUT_MOUSE_MOVE => InputAction::MouseMove {
                norm_x: ev.norm_x,
                norm_y: ev.norm_y,
            },
            NN_INPUT_MOUSE_DOWN => InputAction::MouseDown {
                button: ev.button,
                norm_x: ev.norm_x,
                norm_y: ev.norm_y,
            },
            NN_INPUT_MOUSE_UP => InputAction::MouseUp {
                button: ev.button,
                norm_x: ev.norm_x,
                norm_y: ev.norm_y,
            },
            NN_INPUT_MOUSE_CLICK => InputAction::MouseClick {
                button: ev.button,
                norm_x: ev.norm_x,
                norm_y: ev.norm_y,
            },
            NN_INPUT_SCROLL => InputAction::Scroll {
                delta_x: ev.delta_x,
                delta_y: ev.delta_y,
                norm_x: ev.norm_x,
                norm_y: ev.norm_y,
            },
            NN_INPUT_IME_COMMIT => {
                let utf8 = cstr_to_string(ev.utf8_text).unwrap_or_default();
                InputAction::ImeCommit { utf8 }
            }
            _ => return -3,
        };
        // 微秒级非阻塞投递：MouseMove 走 QUIC Datagram（零 HoL），键鼠点击/IME 走高优先级二进制输入流（零 UI 线程阻塞）
        if c.fast_input
            .send_fast(ev.window_epoch, ev.geometry_epoch, ev.input_seq, action)
        {
            0
        } else {
            -4
        }
    })
}

/// # Safety
/// `ctrl` 与 `text_utf8` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_send_clipboard_text(
    ctrl: *mut NnControllerHandle,
    text_utf8: *const c_char,
) -> i32 {
    ffi_guard(-99, || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return -1;
        };
        let Some(text) = cstr_to_string(text_utf8) else {
            return -2;
        };
        match c
            .rt
            .block_on(async { c.session.lock().await.send_clipboard_text(text).await })
        {
            Ok(()) => 0,
            Err(_) => -3,
        }
    })
}

/// # Safety
/// `ctrl` 必须是由 `nn_controller_connect_*` 返回的有效指针或空指针，且不可重复释放。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_disconnect(ctrl: *mut NnControllerHandle) {
    ffi_guard((), || {
        if ctrl.is_null() {
            return;
        }
        let mut c = unsafe { Box::from_raw(ctrl) };
        // Detached stream tasks may still carry a copy of user_ctx. Drain callbacks
        // before returning control of its lifetime to the C caller.
        *c.callback_gate.write().unwrap() = false;
        if let Some(t) = c.addr_refresh_task.take() {
            t.abort();
        }
        c.rx_task.abort();
        c.rt.block_on(async {
            c.session.lock().await.stop_video();
        });
        if let Some(ep) = c.endpoint.take() {
            c.rt.block_on(ep.close());
        }
    });
}

#[no_mangle]
pub extern "C" fn nn_macos_keycode_to_hid(mac_keycode: u16) -> u32 {
    crate::keymap::macos_keycode_to_hid(mac_keycode).unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn nn_hid_to_macos_keycode(hid_code: u32) -> i32 {
    crate::keymap::hid_to_macos_keycode(hid_code)
        .map(i32::from)
        .unwrap_or(-1)
}

/// # Safety
/// `host` 必须为有效指针，`user_ctx` 在回调有效期内必须存活。
#[no_mangle]
pub unsafe extern "C" fn nn_host_set_file_received_callback(
    host: *mut NnHostHandle,
    user_ctx: *mut c_void,
    cb: NnFileReceivedFn,
) -> i32 {
    ffi_guard(-99, || {
        let Some(h) = (unsafe { host.as_ref() }) else {
            return -1;
        };
        let mut guard = h.extra_cb.lock().unwrap_or_else(|e| e.into_inner());
        guard.file_ctx = user_ctx as usize;
        guard.file_fn = cb;
        0
    })
}

/// # Safety
/// `host` 与 `pcm_interleaved` 必须有效；函数返回前同步编码拷贝，无异步裸指针借用。
#[no_mangle]
pub unsafe extern "C" fn nn_host_push_audio_pcm(
    host: *mut NnHostHandle,
    pts_us: u64,
    sample_rate: u32,
    channels: u8,
    pcm_interleaved: *const i16,
    sample_count: usize,
) -> i32 {
    ffi_guard(-99, || {
        let Some(h) = (unsafe { host.as_ref() }) else {
            return -1;
        };
        if pcm_interleaved.is_null() || sample_count == 0 {
            return 0;
        }
        let samples = unsafe { std::slice::from_raw_parts(pcm_interleaved, sample_count) };
        let Some(pkt) = AudioPacket::encode_pcm_if_audible(pts_us, sample_rate, channels, samples)
        else {
            return 0; // 静音抑制 DTX：0 kbps 跳过发送
        };
        h.audio_tx.send(Arc::new(pkt)).unwrap_or(0) as i32
    })
}

/// # Safety
/// `ctrl` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_set_audio_callback(
    ctrl: *mut NnControllerHandle,
    user_ctx: *mut c_void,
    cb: NnAudioPcmFn,
) -> i32 {
    ffi_guard(-99, || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return -1;
        };
        let mut guard = c.extra_cb.lock().unwrap_or_else(|e| e.into_inner());
        guard.audio_ctx = user_ctx as usize;
        guard.audio_fn = cb;
        0
    })
}

/// # Safety
/// `ctrl` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_set_file_received_callback(
    ctrl: *mut NnControllerHandle,
    user_ctx: *mut c_void,
    cb: NnFileReceivedFn,
) -> i32 {
    ffi_guard(-99, || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return -1;
        };
        let mut guard = c.extra_cb.lock().unwrap_or_else(|e| e.into_inner());
        guard.file_ctx = user_ctx as usize;
        guard.file_fn = cb;
        0
    })
}

/// # Safety
/// `ctrl` 与 `file_path_utf8` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_send_file(
    ctrl: *mut NnControllerHandle,
    file_path_utf8: *const c_char,
) -> i32 {
    ffi_guard(-99, || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return -1;
        };
        let Some(path_str) = cstr_to_string(file_path_utf8) else {
            return -2;
        };
        let conn = c.rt.block_on(async { c.session.lock().await.conn.clone() });
        match c.rt.block_on(async {
            crate::transport::send_file_on_connection(&conn, std::path::Path::new(&path_str), |_, _| {})
                .await
        }) {
            Ok(_) => 0,
            Err(_) => -3,
        }
    })
}

/// # Safety
/// `ctrl` 必须为有效指针。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_is_alive(ctrl: *const NnControllerHandle) -> bool {
    ffi_guard(false, || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return false;
        };
        c.rt.block_on(async { c.session.lock().await.is_alive() })
    })
}

/// 返回按优先级排序的更新检查 JSON URL 列表（R2 国内镜像 `latest.json` 优先，GitHub API 兜底）。
#[no_mangle]
pub extern "C" fn nn_update_check_urls_json() -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let urls = update_check_urls();
        serde_json::to_string(&urls)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// `current_version` 与 `release_json` 必须为有效 C 字符串指针。
#[no_mangle]
pub unsafe extern "C" fn nn_parse_github_release_json(
    current_version: *const c_char,
    release_json: *const c_char,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(cur) = cstr_to_string(current_version) else {
            return ptr::null_mut();
        };
        let Some(body) = cstr_to_string(release_json) else {
            return ptr::null_mut();
        };
        let Some(res) = parse_github_release_json(&cur, &body) else {
            return ptr::null_mut();
        };
        serde_json::to_string(&res)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// `ctrl` 必须为有效指针；返回 JSON 字符串需调用 `nn_string_free` 释放。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_get_display_scale_json(
    ctrl: *mut NnControllerHandle,
    display_index: u32,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return ptr::null_mut();
        };
        let Ok(info) = c
            .rt
            .block_on(async { c.session.lock().await.get_display_scale(display_index).await })
        else {
            return ptr::null_mut();
        };
        serde_json::to_string(&info)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// `ctrl` 必须为有效指针；返回最新 `DisplayScaleInfo` JSON（需 `nn_string_free` 释放），失败返回 NULL。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_set_display_scale_json(
    ctrl: *mut NnControllerHandle,
    display_index: u32,
    scale_pct: u32,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return ptr::null_mut();
        };
        let Ok(info) = c.rt.block_on(async {
            c.session
                .lock()
                .await
                .set_display_scale(display_index, scale_pct)
                .await
        }) else {
            return ptr::null_mut();
        };
        serde_json::to_string(&info)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// 为 Host 注册分辨率查询/切换、流媒体偏好与断连自动恢复回调（macOS 原生 Host 支持）。
#[no_mangle]
pub unsafe extern "C" fn nn_host_set_display_callbacks(
    host: *mut NnHostHandle,
    user_ctx: *mut c_void,
    on_get_modes: NnHostGetDisplayModesFn,
    on_set_mode: NnHostSetDisplayModeFn,
    on_set_stream_prefs: NnHostSetStreamPrefsFn,
    on_session_disconnected: NnHostSessionDisconnectedFn,
) -> i32 {
    ffi_guard(-99, || {
        let Some(h) = (unsafe { host.as_ref() }) else {
            return -1;
        };
        let mut g = h.extra_cb.lock().unwrap_or_else(|e| e.into_inner());
        g.display_ctx = user_ctx as usize;
        g.get_display_modes_fn = on_get_modes;
        g.set_display_mode_fn = on_set_mode;
        g.set_stream_prefs_fn = on_set_stream_prefs;
        g.session_disconnected_fn = on_session_disconnected;
        0
    })
}

/// # Safety
/// `ctrl` 必须为有效指针；返回 JSON 字符串需调用 `nn_string_free` 释放。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_get_display_modes_json(
    ctrl: *mut NnControllerHandle,
    display_index: u32,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return ptr::null_mut();
        };
        let Ok(info) = c
            .rt
            .block_on(async { c.session.lock().await.get_display_modes(display_index).await })
        else {
            return ptr::null_mut();
        };
        serde_json::to_string(&info)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// `ctrl` 必须为有效指针；`width == 0 && height == 0` 表示恢复 Host 原始分辨率。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_set_display_mode_json(
    ctrl: *mut NnControllerHandle,
    display_index: u32,
    width: u32,
    height: u32,
    refresh_hz: u32,
    restore_on_disconnect: bool,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return ptr::null_mut();
        };
        let Ok(info) = c.rt.block_on(async {
            c.session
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
        }) else {
            return ptr::null_mut();
        };
        serde_json::to_string(&info)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// `ctrl` 必须为有效指针；设置远端帧率上限、最大码率上限（Mbps，0=自动）与光标模式。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_set_stream_prefs(
    ctrl: *mut NnControllerHandle,
    max_fps: u32,
    max_bitrate_mbps: u32,
    show_remote_cursor: bool,
) -> i32 {
    ffi_guard(-99, || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return -1;
        };
        let prefs = StreamPreferences {
            max_fps,
            max_bitrate_mbps,
            show_remote_cursor,
            prefer_444: false,
            prefer_hdr: false,
        };
        match c
            .rt
            .block_on(async { c.session.lock().await.set_stream_preferences(prefs).await })
        {
            Ok(_) => 0,
            Err(_) => -2,
        }
    })
}

/// # Safety
/// The handle must remain live during this call. Free the returned JSON with nn_string_free.
#[no_mangle]
pub unsafe extern "C" fn nn_controller_video_status_v1(
    ctrl: *mut NnControllerHandle,
    window_epoch: u64,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return ptr::null_mut();
        };
        c.rt.block_on(async {
            let session = c.session.lock().await;
            let Some((limit, fps, geometry, broken)) = session.video_status(window_epoch) else {
                return ptr::null_mut();
            };
            let confirmed = session.verifies_video_profile;
            let color = session.video_color_snapshot(window_epoch);
            let (color_space, chroma, sdr_white_nits, max_lum, cfg_gen, codec_code) = match color {
                Some(c) => (
                    if c.color_space == VideoColorSpace::Hdr10PqBt2020 {
                        "hdr10_pq"
                    } else {
                        "sdr"
                    },
                    if c.codec.is_444() { "444" } else { "420" },
                    c.sdr_white_nits,
                    c.max_luminance_nits,
                    c.codec_config_gen,
                    c.codec as u8,
                ),
                None => ("sdr", "420", 203, 0, 0, 0),
            };
            into_c_string(
                serde_json::json!({
                    "negotiatedLimit": limit,
                    "effectiveFps": confirmed.then_some(fps),
                    "confirmed": confirmed,
                    "peerMinor": session.peer_minor,
                    "lastAccepted": session.last_preference_accepted,
                    "geometry": geometry,
                    "brokenThrough": broken,
                    "colorSpace": color_space,
                    "chroma": chroma,
                    "sdrWhiteNits": sdr_white_nits,
                    "maxLuminanceNits": max_lum,
                    "codecConfigGen": cfg_gen,
                    "codec": codec_code
                })
                .to_string(),
            )
        })
    })
}

/// # Safety
/// `host` 必须为有效指针；返回当前在线连入本机的控制端会话列表 JSON（需 `nn_string_free` 释放）。
#[no_mangle]
pub unsafe extern "C" fn nn_host_active_sessions_json(host: *mut NnHostHandle) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(h) = (unsafe { host.as_ref() }) else {
            return ptr::null_mut();
        };
        let sessions = h
            .rt
            .block_on(async { h.state.lock().await.active_sessions_snapshot() });
        serde_json::to_string(&sessions)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// `host` 必须为有效指针；立即断开指定 `session_id` 的在线控制端（不吊销其长期配对信任）。
#[no_mangle]
pub unsafe extern "C" fn nn_host_disconnect_session(
    host: *mut NnHostHandle,
    session_id: u64,
) -> i32 {
    ffi_guard(-99, || {
        let Some(h) = (unsafe { host.as_ref() }) else {
            return -1;
        };
        let ok = h
            .rt
            .block_on(async { h.state.lock().await.disconnect_session(session_id) });
        if ok { 0 } else { -2 }
    })
}

/// # Safety
/// `ctrl` 必须为有效指针；返回主控端实时网速/延迟/丢包/BBR3 带宽遥测 JSON（需 `nn_string_free` 释放）。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_telemetry_json(
    ctrl: *mut NnControllerHandle,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return ptr::null_mut();
        };
        let snap = c
            .rt
            .block_on(async { c.session.lock().await.telemetry_snapshot() });
        serde_json::to_string(&snap)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// `custom_url_or_null` 可为 NULL；返回含自定义镜像优先级的更新检查 URL JSON 数组（需 `nn_string_free` 释放）。
#[no_mangle]
pub unsafe extern "C" fn nn_update_check_urls_with_custom_json(
    custom_url_or_null: *const c_char,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let custom = cstr_to_string(custom_url_or_null);
        let urls = update_check_urls_with_custom(custom.as_deref());
        serde_json::to_string(&urls)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// `current_version`、`release_json`、`platform_key` 必须为有效 C 字符串，`custom_mirror_or_null` 可为 NULL。
#[no_mangle]
pub unsafe extern "C" fn nn_parse_release_for_platform_json(
    current_version: *const c_char,
    release_json: *const c_char,
    platform_key: *const c_char,
    custom_mirror_or_null: *const c_char,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(cur) = cstr_to_string(current_version) else {
            return ptr::null_mut();
        };
        let Some(body) = cstr_to_string(release_json) else {
            return ptr::null_mut();
        };
        let platform = cstr_to_string(platform_key).unwrap_or_default();
        let custom_mirror = cstr_to_string(custom_mirror_or_null);
        let Some(res) = parse_release_json_for_platform(
            &cur,
            &body,
            &platform,
            custom_mirror.as_deref(),
        ) else {
            return ptr::null_mut();
        };
        serde_json::to_string(&res)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

/// # Safety
/// `sums_text` 与 `filename` 必须为有效 C 字符串；返回匹配的 64 位 SHA-256 十六进制字符串或 NULL。
#[no_mangle]
pub unsafe extern "C" fn nn_extract_sha256_for_file(
    sums_text: *const c_char,
    filename: *const c_char,
) -> *mut c_char {
    ffi_guard(ptr::null_mut(), || {
        let Some(sums) = cstr_to_string(sums_text) else {
            return ptr::null_mut();
        };
        let Some(fname) = cstr_to_string(filename) else {
            return ptr::null_mut();
        };
        parse_sha256sums_for_file(&sums, &fname)
            .map(into_c_string)
            .unwrap_or(ptr::null_mut())
    })
}

#[no_mangle]
pub extern "C" fn nn_video_trace_point(
    stage: u8,
    window: u64,
    segment: u64,
    sequence: u64,
    value: u64,
) {
    use nn_video_trace::Stage;
    let stage = match stage {
        1 => Stage::Decoded,
        2 => Stage::Presented,
        3 => Stage::Render,
        _ => return,
    };
    nn_video_trace::record(stage, window, segment, sequence, 0, value);
}

/// # Safety
/// v2 Host 入口：保留 `udp_port`，对 `caps_json` 施加 4 KiB 严格校验，仅当 `video_v2_or_null` 完整提供确认回调时广播 `minor = 2`。
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn nn_host_start_v2(
    rt: *mut NnRuntimeHandle,
    data_dir: *const c_char,
    policy_code: u8,
    relay_url_or_null: *const c_char,
    udp_port: u16,
    caps_json: *const c_char,
    callbacks: NnHostCallbacksC,
    video_v2_or_null: *const NnHostVideoCallbacksV2,
) -> *mut NnHostHandle {
    ffi_guard(ptr::null_mut(), || {
        let Some(rt_ref) = (unsafe { rt.as_ref() }) else {
            return ptr::null_mut();
        };
        let Some(dir_str) = cstr_to_string(data_dir) else {
            return ptr::null_mut();
        };
        let Some(policy) = parse_policy(policy_code, cstr_to_string(relay_url_or_null)) else {
            return ptr::null_mut();
        };
        let Ok(mut caps) = parse_caps_json_bounded(caps_json) else {
            return ptr::null_mut();
        };
        let video_v2 = unsafe { video_v2_or_null.as_ref() }.copied();
        let confirmed_v2 = video_v2.as_ref().is_some_and(|v| v.is_complete());
        if !confirmed_v2 {
            // 未提供完整确认回调时强制降回保守能力（<= 60 fps，禁用 HDR / 4:4:4）
            caps.max_fps = caps.max_fps.min(60);
            caps.hevc_8bit_444 = false;
            caps.hevc_10bit_444 = false;
            caps.hdr10_pq = false;
            caps.hevc_10bit_main10 = false;
            caps.max_bitrate_mbps = caps.max_bitrate_mbps.min(80);
        }

        let dir = PathBuf::from(dir_str);
        let Ok(identity) = DeviceIdentity::load_or_create(&dir) else {
            return ptr::null_mut();
        };
        let Ok(trust) = TrustStore::load_or_default(&dir) else {
            return ptr::null_mut();
        };
        let rt_arc = Arc::clone(&rt_ref.rt);
        let Ok(ep) = rt_arc.block_on(NnEndpoint::bind_host(&identity, policy, udp_port)) else {
            return ptr::null_mut();
        };
        let endpoint_id_str = ep.id().to_string();
        let mut host_state = HostState::new(ep.id(), trust);
        host_state.host_capabilities = caps;
        let extra_cb = Arc::new(std::sync::Mutex::new(ExtraCallbacks::default()));
        host_state.hooks = Some(Arc::new(CBridgeHostHooks {
            cb: callbacks,
            extra: Arc::clone(&extra_cb),
            video_v2,
        }));
        host_state.trust_save_dir = Some(dir.clone());

        let video_tx = host_state.video_sender();
        let audio_tx = host_state.audio_sender();
        let state = Arc::new(Mutex::new(host_state));
        let ep_accept = ep.endpoint().clone();
        let st_accept = Arc::clone(&state);
        let save_dir = dir.clone();
        let accept_task = rt_arc.spawn(async move {
            while let Some(incoming) = ep_accept.accept().await {
                let st = Arc::clone(&st_accept);
                let d = save_dir.clone();
                tokio::spawn(async move {
                    if let Ok(conn) = incoming.await {
                        if handle_host_connection(conn, Arc::clone(&st)).await.is_ok() {
                            let snapshot = st.lock().await.trust.clone();
                            let _ = snapshot.save(&d);
                        }
                    }
                });
            }
        });

        Box::into_raw(Box::new(NnHostHandle {
            rt: rt_arc,
            data_dir: dir,
            endpoint: Some(ep),
            endpoint_id_str,
            state,
            video_tx,
            audio_tx,
            extra_cb,
            accept_task,
        }))
    })
}

/// # Safety
/// Host 通知目标显示器 HDR 状态或 SDR 白点发生变更，由 `nn-core` 门控定向推送或热切。
#[no_mangle]
pub unsafe extern "C" fn nn_host_notify_display_color_change_v1(
    host: *mut NnHostHandle,
    scope_kind: u8,
    target_id: u64,
    hdr_active: bool,
    sdr_white_nits: u16,
    max_luminance_nits: u16,
) -> i32 {
    ffi_guard(-99, || {
        let Some(h) = (unsafe { host.as_ref() }) else {
            return -1;
        };
        let scope = match scope_kind {
            NN_SCOPE_SINGLE_WINDOW => ShareScope::SingleWindow {
                window_id: target_id,
            },
            NN_SCOPE_AUTHORIZED_APP => ShareScope::AuthorizedApp {
                app_pid: target_id as u32,
            },
            NN_SCOPE_DISPLAY => ShareScope::Display {
                display_id: target_id as u32,
            },
            _ => return -2,
        };
        let state = Arc::clone(&h.state);
        let display = TargetDisplayState {
            hdr_active,
            sdr_white_nits,
            max_luminance_nits,
        };
        h.rt.spawn(async move {
            notify_display_color_change(&state, scope, display).await;
        });
        0
    })
}

/// # Safety
/// v2 票据连接入口：接受实测 `caps_json`（4 KiB 严格校验，非法直接失败关闭）。
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn nn_controller_connect_ticket_v2(
    rt: *mut NnRuntimeHandle,
    data_dir: *const c_char,
    policy_code: u8,
    relay_url_or_null: *const c_char,
    ticket_str: *const c_char,
    client_label: *const c_char,
    caps_json: *const c_char,
    callbacks: NnControllerCallbacksC,
) -> *mut NnControllerHandle {
    ffi_guard(ptr::null_mut(), || {
        let Some(rt_ref) = (unsafe { rt.as_ref() }) else {
            return ptr::null_mut();
        };
        let Some(dir_str) = cstr_to_string(data_dir) else {
            return ptr::null_mut();
        };
        let Some(raw_ticket) = cstr_to_string(ticket_str) else {
            return ptr::null_mut();
        };
        let Ok(caps) = parse_caps_json_bounded(caps_json) else {
            return ptr::null_mut();
        };
        let label = cstr_to_string(client_label).unwrap_or_else(|| "macos-controller".into());
        let Some(policy) = parse_policy(policy_code, cstr_to_string(relay_url_or_null)) else {
            return ptr::null_mut();
        };
        let dir = PathBuf::from(dir_str);
        let Ok(identity) = DeviceIdentity::load_or_create(&dir) else {
            return ptr::null_mut();
        };
        let Ok(mut trust) = TrustStore::load_or_default(&dir) else {
            return ptr::null_mut();
        };
        let Ok(ticket) = PairingTicket::decode(&raw_ticket) else {
            return ptr::null_mut();
        };

        let rt_arc = Arc::clone(&rt_ref.rt);
        let res = rt_arc.block_on(async {
            let ep = NnEndpoint::bind(&identity, policy)
                .await?
                .with_decoder(caps);
            let session = ControllerSession::connect_with_ticket(
                &ep,
                &ticket,
                label,
                PermissionMask::FULL_CONTROL,
            )
            .await?;
            Ok::<_, crate::NnError>((ep, session))
        });

        let Ok((ep, session)) = res else {
            return ptr::null_mut();
        };
        let paired_host_id = ticket.host_endpoint_id().ok();
        if let Some(host_id) = paired_host_id {
            trust.upsert_known_host(
                host_id,
                format!("Host {}", &host_id.to_string()[..8]),
                ticket.direct_addrs,
                ticket.relay_urls,
            );
            let observed_direct = session.observed_direct_addrs();
            let observed_relays = session.observed_relay_urls();
            trust.refresh_known_host_addrs(host_id, &observed_direct, &observed_relays);
            let _ = trust.save(&dir);
        }

        let session_epoch = session.session_epoch;
        let fast_input = {
            let _enter = rt_arc.enter();
            session.create_fast_input_sender()
        };
        let extra_cb = Arc::new(std::sync::Mutex::new(ExtraCallbacks::default()));
        let session = Arc::new(Mutex::new(session));
        let callback_gate = Arc::new(std::sync::RwLock::new(true));
        let rx_task = spawn_controller_uni_rx(
            &rt_arc,
            &session,
            callback_gate.clone(),
            SendControllerCb(callbacks),
            Arc::clone(&extra_cb),
        );
        let addr_refresh_task = paired_host_id.map(|hid| {
            spawn_post_connect_addr_refresh(&rt_arc, dir, hid, Arc::clone(&session))
        });

        Box::into_raw(Box::new(NnControllerHandle {
            rt: rt_arc,
            endpoint: Some(ep),
            session,
            callback_gate,
            fast_input,
            session_epoch,
            extra_cb,
            rx_task,
            addr_refresh_task,
        }))
    })
}

/// # Safety
/// v2 免票据持久化重连入口：接受实测 `caps_json`（4 KiB 严格校验，非法直接失败关闭）。
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn nn_controller_connect_persisted_v2(
    rt: *mut NnRuntimeHandle,
    data_dir: *const c_char,
    policy_code: u8,
    relay_url_or_null: *const c_char,
    host_endpoint_id: *const c_char,
    client_label: *const c_char,
    caps_json: *const c_char,
    callbacks: NnControllerCallbacksC,
) -> *mut NnControllerHandle {
    ffi_guard(ptr::null_mut(), || {
        let Some(rt_ref) = (unsafe { rt.as_ref() }) else {
            return ptr::null_mut();
        };
        let Some(dir_str) = cstr_to_string(data_dir) else {
            return ptr::null_mut();
        };
        let Some(host_str) = cstr_to_string(host_endpoint_id) else {
            return ptr::null_mut();
        };
        let Ok(host_id) = host_str.parse::<EndpointId>() else {
            return ptr::null_mut();
        };
        let Ok(caps) = parse_caps_json_bounded(caps_json) else {
            return ptr::null_mut();
        };
        let label = cstr_to_string(client_label).unwrap_or_else(|| "macos-controller".into());
        let relay_opt = cstr_to_string(relay_url_or_null);
        let Some(policy) = parse_policy(policy_code, relay_opt.clone()) else {
            return ptr::null_mut();
        };
        let dir = PathBuf::from(dir_str);
        let Ok(identity) = DeviceIdentity::load_or_create(&dir) else {
            return ptr::null_mut();
        };
        let Ok(trust) = TrustStore::load_or_default(&dir) else {
            return ptr::null_mut();
        };
        let Some(known) = trust.get_known_host(&host_id) else {
            return ptr::null_mut();
        };

        let mut target = EndpointAddr::new(host_id);
        for a in &known.direct_addrs {
            target = target.with_ip_addr(*a);
        }
        for r in &known.relay_urls {
            if let Ok(u) = r.parse() {
                target = target.with_relay_url(u);
            }
        }
        if let Some(extra_relay) = relay_opt {
            if let Ok(u) = extra_relay.parse() {
                target = target.with_relay_url(u);
            }
        }

        let rt_arc = Arc::clone(&rt_ref.rt);
        let res = rt_arc.block_on(async {
            let ep = NnEndpoint::bind(&identity, policy)
                .await?
                .with_decoder(caps);
            let session = ControllerSession::connect_persisted(
                &ep,
                &target,
                label,
                PermissionMask::FULL_CONTROL,
            )
            .await?;
            Ok::<_, crate::NnError>((ep, session))
        });

        let Ok((ep, session)) = res else {
            return ptr::null_mut();
        };
        let observed_direct = session.observed_direct_addrs();
        let observed_relays = session.observed_relay_urls();
        persist_observed_host_addrs(&dir, host_id, &observed_direct, &observed_relays);

        let session_epoch = session.session_epoch;
        let fast_input = {
            let _enter = rt_arc.enter();
            session.create_fast_input_sender()
        };
        let extra_cb = Arc::new(std::sync::Mutex::new(ExtraCallbacks::default()));
        let session = Arc::new(Mutex::new(session));
        let callback_gate = Arc::new(std::sync::RwLock::new(true));
        let rx_task = spawn_controller_uni_rx(
            &rt_arc,
            &session,
            callback_gate.clone(),
            SendControllerCb(callbacks),
            Arc::clone(&extra_cb),
        );
        let addr_refresh_task = Some(spawn_post_connect_addr_refresh(
            &rt_arc,
            dir,
            host_id,
            Arc::clone(&session),
        ));

        Box::into_raw(Box::new(NnControllerHandle {
            rt: rt_arc,
            endpoint: Some(ep),
            session,
            callback_gate,
            fast_input,
            session_epoch,
            extra_cb,
            rx_task,
            addr_refresh_task,
        }))
    })
}

/// # Safety
/// v2 流媒体偏好热切入口（支持 144 fps、500 Mbps、prefer_444、prefer_hdr）。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_set_stream_prefs_v2(
    ctrl: *mut NnControllerHandle,
    max_fps: u32,
    max_bitrate_mbps: u32,
    show_remote_cursor: bool,
    prefer_444: bool,
    prefer_hdr: bool,
) -> i32 {
    ffi_guard(-99, || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return -1;
        };
        let prefs = StreamPreferences {
            max_fps,
            max_bitrate_mbps,
            show_remote_cursor,
            prefer_444,
            prefer_hdr,
        };
        match c
            .rt
            .block_on(async { c.session.lock().await.set_stream_preferences(prefs).await })
        {
            Ok(_) => 0,
            Err(_) => -2,
        }
    })
}

/// # Safety
/// RD-056: 按 VIEW 权限上报当前活跃 window_epoch / codec_config_gen 连续异步硬解失败以触发排除降级。
#[no_mangle]
pub unsafe extern "C" fn nn_controller_report_decode_failure_v1(
    ctrl: *mut NnControllerHandle,
    window_epoch: u64,
    failed_codec_config_gen: u32,
    failed_codec: u8,
) -> i32 {
    ffi_guard(-99, || {
        let Some(c) = (unsafe { ctrl.as_ref() }) else {
            return -1;
        };
        let Ok(codec) = VideoCodec::from_u8(failed_codec) else {
            return -2;
        };
        match c.rt.block_on(async {
            c.session
                .lock()
                .await
                .report_decode_failure(window_epoch, failed_codec_config_gen, codec)
                .await
        }) {
            Ok(()) => 0,
            Err(_) => -3,
        }
    })
}
