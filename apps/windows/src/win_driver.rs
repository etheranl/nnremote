//! Windows 真机平台驱动实现：将 `nn-win-platform` 的 WGC/DXGI 采集、Media Foundation 硬编硬解、
//! 独立任务栏 D3D11 远端窗口、`SendInput` 与隐私剪贴板接入 `AppEngine`。

#![cfg(windows)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use nn_core::{
    keymap, CaptureSpec, EncodedAccessUnit, InputAction, ShareScope, TargetDisplayState,
    VideoCodec, VideoColorSpace,
};
use nn_win_platform::audio::{WinAudioLoopbackCapture, WinAudioPlayer};
use nn_win_platform::autostart;
use nn_win_platform::capture::{CaptureOptions, CaptureTarget, WinCapturePipeline};
use nn_win_platform::capture_surface::{
    current_owned_texture_bytes, estimate_capture_vram_bytes,
    query_default_adapter_vram_available_bytes, MAX_TEXTURE_BYTES, TOTAL_CAPTURE_VRAM_BUDGET,
};
use nn_win_platform::clipboard::WinClipboardSync;
use nn_win_platform::d3d_window::RemoteWin32Window;
use nn_win_platform::display_hdr;
use nn_win_platform::win_http;
use nn_win_platform::{
    display_scale, input, mf_codec, window_catalog, CursorKind, EncodedPacket, RemoteWindowEvent,
    WinCodecKind, WinColorSpace, WinDisplayModesView, WinDisplayScaleView, WinHwKey, WinRect,
    WinViewScaleMode, WinWindowInfo,
};

use crate::app_engine::PlatformDriver;

const MAX_CONCURRENT_CAPTURES: usize = 4;

struct RemoteWindowSlot {
    window: RemoteWin32Window,
    decoder: Mutex<Option<mf_codec::MfHardwareDecoder>>,
}

struct ActiveCaptureSlot {
    pipe: WinCapturePipeline,
    _permit: tokio::sync::OwnedSemaphorePermit,
    est_owned_bytes: u64,
    est_wgc_bytes: u64,
}

pub struct WinPlatformDriver {
    captures: Mutex<HashMap<u64, ActiveCaptureSlot>>,
    capture_budget: Arc<tokio::sync::Semaphore>,
    retiring_wgc_bytes: Arc<std::sync::atomic::AtomicU64>,
    retiring_count: Arc<std::sync::atomic::AtomicUsize>,
    retiring_done: Arc<(Mutex<()>, std::sync::Condvar)>,
    remote_windows: Mutex<HashMap<u64, Arc<RemoteWindowSlot>>>,
    host_clipboard: Mutex<WinClipboardSync>,
    ctrl_clipboard: Mutex<WinClipboardSync>,
    host_audio: Mutex<Option<WinAudioLoopbackCapture>>,
    ctrl_audio: Mutex<WinAudioPlayer>,
    ctrl_view_scale_mode: AtomicU8,
}

impl Default for WinPlatformDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl WinPlatformDriver {
    pub fn new() -> Self {
        Self {
            captures: Mutex::new(HashMap::new()),
            remote_windows: Mutex::new(HashMap::new()),
            host_clipboard: Mutex::new(WinClipboardSync::new()),
            ctrl_clipboard: Mutex::new(WinClipboardSync::new()),
            host_audio: Mutex::new(None),
            ctrl_audio: Mutex::new(WinAudioPlayer::new()),
            capture_budget: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_CAPTURES)),
            retiring_wgc_bytes: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            retiring_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            retiring_done: Arc::new((Mutex::new(()), std::sync::Condvar::new())),
            ctrl_view_scale_mode: AtomicU8::new(WinViewScaleMode::Fit.as_u8()),
        }
    }

    /// 热切或启动新采集前对在途 `nn-retire` 回收线程做有界排空（RD-038）。
    fn drain_retiring_bounded(&self, timeout: std::time::Duration) {
        if self.retiring_count.load(Ordering::Acquire) == 0 {
            return;
        }
        let (lock, cv) = &*self.retiring_done;
        let deadline = std::time::Instant::now() + timeout;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while self.retiring_count.load(Ordering::Acquire) > 0 {
            let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                break;
            };
            let (g, _) = cv.wait_timeout(guard, rem).unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
    }
}

impl PlatformDriver for WinPlatformDriver {
    fn probe_hevc_hardware(&self) -> bool {
        mf_codec::probe_hevc_hardware()
    }

    fn probe_hevc_hardware_encoder(&self) -> bool {
        mf_codec::probe_hevc_hardware_encoder()
    }

    fn probe_hevc_main10_hdr_encoder(&self) -> Option<u32> {
        mf_codec::probe_hevc_main10_hdr_hardware_encoder()
    }

    fn probe_hevc_8bit_444_encoder(&self) -> Option<u32> {
        nn_win_platform::onevpl_codec::probe_onevpl_encoder(
            WinCodecKind::Hevc8Bit444,
            WinColorSpace::SdrBt709,
        )
        .or_else(|| {
            nn_win_platform::nvenc_codec::probe_nvenc_encoder(
                WinCodecKind::Hevc8Bit444,
                WinColorSpace::SdrBt709,
            )
        })
    }

    fn probe_hevc_10bit_444_hdr_encoder(&self) -> Option<u32> {
        nn_win_platform::onevpl_codec::probe_onevpl_encoder(
            WinCodecKind::Hevc10Bit444,
            WinColorSpace::Hdr10PqBt2020,
        )
        .or_else(|| {
            nn_win_platform::nvenc_codec::probe_nvenc_encoder(
                WinCodecKind::Hevc10Bit444,
                WinColorSpace::Hdr10PqBt2020,
            )
        })
    }

    fn query_target_display_state(&self, scope: &ShareScope) -> TargetDisplayState {
        let hwnd = match scope {
            ShareScope::SingleWindow { window_id } => Some(*window_id),
            _ => None,
        };
        let st = display_hdr::query_target_hdr_state(hwnd);
        TargetDisplayState {
            hdr_active: st.hdr_active,
            sdr_white_nits: st.sdr_white_nits,
            max_luminance_nits: st.max_luminance_nits,
        }
    }

    fn capture_fps_limit(&self) -> u32 {
        nn_win_platform::capture::capture_fps_limit()
    }

    fn list_windows(&self) -> Vec<WinWindowInfo> {
        window_catalog::enumerate_shareable_windows()
    }

    fn start_capture(
        &self,
        spec: &CaptureSpec,
        on_packet: Arc<dyn Fn(EncodedPacket) + Send + Sync>,
        on_lost: Arc<dyn Fn(u64) + Send + Sync>,
    ) -> Result<(), String> {
        // RD-038: 发起新采集/影子准备前对在途退役线程做有界排空（200ms），避免短暂双倍占槽误拒绝
        self.drain_retiring_bounded(std::time::Duration::from_millis(200));

        // 1. active + shadow + retiring <= MAX_CONCURRENT_CAPTURES (4)
        let permit = self
            .capture_budget
            .clone()
            .try_acquire_owned()
            .map_err(|_| "采集并发上限（4 路含影子与回收管线）已满")?;

        let (target, est_w, est_h, hdr_src_active) = match spec.scope {
            ShareScope::SingleWindow { window_id } => {
                let (pid, _) = spec.instance.ok_or("缺少窗口实例")?;
                if !self.valid_capture_window(window_id, pid) {
                    return Err("窗口已失效".into());
                }
                let rect = window_catalog::get_window_content_rect(window_id);
                let (w, h) = rect
                    .map(|r| (r.width.max(64), r.height.max(64)))
                    .unwrap_or((spec.profile.max_width, spec.profile.max_height));
                let hdr_st = display_hdr::query_target_hdr_state(Some(window_id));
                (
                    CaptureTarget::Window {
                        hwnd: window_id,
                        pid,
                    },
                    w,
                    h,
                    hdr_st.hdr_active
                        || spec.profile.color_space == VideoColorSpace::Hdr10PqBt2020,
                )
            }
            ShareScope::Display { display_id: 0 } => {
                let (w, h) = display_scale::primary_screen_resolution();
                let hdr_st = display_hdr::query_target_hdr_state(None);
                (
                    CaptureTarget::PrimaryDisplay,
                    w,
                    h,
                    hdr_st.hdr_active
                        || spec.profile.color_space == VideoColorSpace::Hdr10PqBt2020,
                )
            }
            _ => return Err("无法精确采集此目标".into()),
        };

        let codec = match spec.profile.codec {
            VideoCodec::H264_8Bit => WinCodecKind::H264,
            VideoCodec::Hevc8BitMain => WinCodecKind::Hevc,
            VideoCodec::Hevc10BitMain10 => WinCodecKind::Hevc10BitMain10,
            VideoCodec::Hevc8Bit444 => WinCodecKind::Hevc8Bit444,
            VideoCodec::Hevc10Bit444 => WinCodecKind::Hevc10Bit444,
        };
        let color_space = match spec.profile.color_space {
            VideoColorSpace::SdrBt709 => WinColorSpace::SdrBt709,
            VideoColorSpace::Hdr10PqBt2020 => WinColorSpace::Hdr10PqBt2020,
        };

        // RD-038 双轨显存预检（Track A 自有纹理 <= 1536 MiB，Track B 含 WGC 源池 <= min(2048 MiB, 适配器可用显存)）
        let (est_owned_bytes, est_wgc_bytes) = estimate_capture_vram_bytes(
            est_w.min(spec.profile.max_width),
            est_h.min(spec.profile.max_height),
            codec.is_10bit(),
            codec.is_444(),
            hdr_src_active,
        );
        let (active_est_owned, active_est_wgc) = {
            let guard = self.captures.lock().unwrap();
            guard.values().fold((0u64, 0u64), |(o, w), slot| {
                (o.saturating_add(slot.est_owned_bytes), w.saturating_add(slot.est_wgc_bytes))
            })
        };
        let projected_owned = current_owned_texture_bytes()
            .max(active_est_owned)
            .saturating_add(est_owned_bytes);
        if projected_owned > MAX_TEXTURE_BYTES {
            return Err(format!(
                "自有采集纹理显存预算不足（预计 {:.1} MiB > 1536 MiB）",
                projected_owned as f64 / (1024.0 * 1024.0)
            ));
        }
        let projected_wgc = active_est_wgc
            .saturating_add(self.retiring_wgc_bytes.load(Ordering::Acquire))
            .saturating_add(est_wgc_bytes);
        let projected_total = projected_owned.saturating_add(projected_wgc);
        let track_b_limit = match query_default_adapter_vram_available_bytes() {
            Some(avail) => TOTAL_CAPTURE_VRAM_BUDGET.min(
                avail.saturating_add(current_owned_texture_bytes().max(active_est_owned))
                    .saturating_add(active_est_wgc),
            ),
            None => TOTAL_CAPTURE_VRAM_BUDGET,
        };
        if projected_total > track_b_limit {
            return Err(format!(
                "总采集显存预算不足（预计 {:.1} MiB > 可用上限 {:.1} MiB）",
                projected_total as f64 / (1024.0 * 1024.0),
                track_b_limit as f64 / (1024.0 * 1024.0)
            ));
        }

        let user_bps = spec.prefs.max_bitrate_mbps.saturating_mul(1_000_000);
        let auto_cap = nn_core::auto_window_bitrate_cap_bps(&spec.profile);
        // RD-055: 为 MFT 静态 MAX_BITRATE 与 VBV 预先按会话档位留足 1.5x 峰值余量（上限 500 Mbps）
        let base_cap = if user_bps > 0 { user_bps } else { auto_cap };
        let peak_bitrate_bps = ((u64::from(base_cap) * 15) / 10).min(500_000_000) as u32;
        let options = CaptureOptions {
            target,
            stream: spec.id,
            codec,
            color_space,
            fps: spec.profile.max_fps,
            show_remote_cursor: spec.prefs.show_remote_cursor,
            bitrate_bps: user_bps,
            peak_bitrate_bps,
        };
        let pipe = WinCapturePipeline::start(options, on_lost, move |pkt| on_packet(pkt))?;
        self.captures.lock().unwrap().insert(
            spec.id,
            ActiveCaptureSlot {
                pipe,
                _permit: permit,
                est_owned_bytes,
                est_wgc_bytes,
            },
        );
        Ok(())
    }

    fn valid_capture_window(&self, hwnd: u64, pid: u32) -> bool {
        window_catalog::matches_capture_window(hwnd, pid)
    }

    fn stop_capture(&self, window_epoch: u64) {
        let old = self.captures.lock().unwrap().remove(&window_epoch);
        if let Some(mut slot) = old {
            slot.pipe.request_stop();
            let wgc_bytes = slot.est_wgc_bytes;
            self.retiring_wgc_bytes
                .fetch_add(wgc_bytes, Ordering::AcqRel);
            self.retiring_count.fetch_add(1, Ordering::AcqRel);
            let retiring_wgc = Arc::clone(&self.retiring_wgc_bytes);
            let retiring_cnt = Arc::clone(&self.retiring_count);
            let retiring_done = Arc::clone(&self.retiring_done);
            let _ = std::thread::Builder::new()
                .name("nn-retire".into())
                .spawn(move || {
                    slot.pipe.stop();
                    drop(slot);
                    retiring_wgc.fetch_sub(wgc_bytes, Ordering::AcqRel);
                    if retiring_cnt.fetch_sub(1, Ordering::AcqRel) == 1 {
                        let (lock, cv) = &*retiring_done;
                        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
                        cv.notify_all();
                    }
                });
        }
    }
    fn stop_all_captures(&self) {
        let old = std::mem::take(&mut *self.captures.lock().unwrap());
        for slot in old.values() {
            slot.pipe.request_stop();
        }
        for mut slot in old.into_values() {
            slot.pipe.stop();
        }
        self.drain_retiring_bounded(std::time::Duration::from_millis(1000));
    }
    fn request_capture_keyframe(&self, window_epoch: u64) {
        if let Some(slot) = self.captures.lock().unwrap().get(&window_epoch) {
            slot.pipe.request_keyframe();
        }
    }
    fn set_host_bitrate(&self, id: u64, bitrate_bps: u32) {
        if let Some(slot) = self.captures.lock().unwrap().get(&id) {
            slot.pipe.set_bitrate(bitrate_bps);
        }
    }

    fn resize_host_window(&self, hwnd: u64, logical_w: u32, logical_h: u32) -> Option<WinRect> {
        window_catalog::resize_window(hwnd, logical_w, logical_h)
    }

    fn get_host_display_scale(&self, display_index: u32) -> WinDisplayScaleView {
        display_scale::get_display_scale(display_index)
    }

    fn set_host_display_scale(
        &self,
        display_index: u32,
        scale_pct: u32,
    ) -> Result<WinDisplayScaleView, String> {
        display_scale::set_display_scale(display_index, scale_pct)
    }

    fn get_host_display_modes(&self, display_index: u32) -> WinDisplayModesView {
        display_scale::get_display_modes(display_index)
    }

    fn set_host_display_mode(
        &self,
        display_index: u32,
        width: u32,
        height: u32,
        refresh_hz: u32,
        restore_on_disconnect: bool,
    ) -> Result<WinDisplayModesView, String> {
        display_scale::set_display_mode(
            display_index,
            width,
            height,
            refresh_hz,
            restore_on_disconnect,
        )
    }

    fn restore_host_displays(&self) {
        display_scale::restore_all_displays();
    }

    fn local_client_resolution(&self) -> (u32, u32) {
        display_scale::primary_screen_resolution()
    }

    fn set_remote_view_scale_mode(&self, mode: WinViewScaleMode) {
        self.ctrl_view_scale_mode
            .store(mode.as_u8(), Ordering::Relaxed);
        let guard = self
            .remote_windows
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for slot in guard.values() {
            slot.window.set_view_scale_mode(mode);
        }
    }

    fn set_remote_stats_hud(&self, suffix: &str) {
        let guard = self
            .remote_windows
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for slot in guard.values() {
            slot.window.set_stats_hud(suffix);
        }
    }

    fn http_get_text(&self, url: &str) -> Result<String, String> {
        let ua = format!("NNRemote/{}", env!("CARGO_PKG_VERSION"));
        win_http::http_get_text(url, &ua, 10_000)
    }

    fn http_download_file(
        &self,
        url: &str,
        dest: &Path,
        on_progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
    ) -> Result<u64, String> {
        let ua = format!("NNRemote/{}", env!("CARGO_PKG_VERSION"));
        win_http::http_download_file(url, &ua, dest, move |done, total| on_progress(done, total))
    }

    fn launch_installer(&self, path: &Path) {
        autostart::open_url_or_path(&path.to_string_lossy());
    }

    fn open_url(&self, url: &str) {
        autostart::open_url_or_path(url);
    }

    fn inject_host_input(
        &self,
        target_rect: WinRect,
        target_hwnd: Option<u64>,
        action: &InputAction,
    ) {
        let rect = match target_hwnd {
            Some(hwnd) => window_catalog::get_window_content_rect(hwnd).unwrap_or(target_rect),
            None => input::primary_monitor_rect(),
        };

        let injected = match action {
            InputAction::MouseMove { norm_x, norm_y } => {
                input::inject_mouse_move(rect, *norm_x, *norm_y)
            }
            InputAction::MouseDown {
                button,
                norm_x,
                norm_y,
            } => input::inject_mouse_button(rect, target_hwnd, *button, true, *norm_x, *norm_y),
            InputAction::MouseUp {
                button,
                norm_x,
                norm_y,
            } => input::inject_mouse_button(rect, target_hwnd, *button, false, *norm_x, *norm_y),
            InputAction::MouseClick {
                button,
                norm_x,
                norm_y,
            } => {
                input::inject_mouse_button(rect, target_hwnd, *button, true, *norm_x, *norm_y)
                    & input::inject_mouse_button(
                        rect,
                        target_hwnd,
                        *button,
                        false,
                        *norm_x,
                        *norm_y,
                    )
            }
            InputAction::Scroll {
                delta_x,
                delta_y,
                norm_x,
                norm_y,
            } => input::inject_scroll(rect, *delta_x, *delta_y, *norm_x, *norm_y),
            InputAction::KeyDown { scancode } => {
                if let Some(spec) = keymap::hid_to_win_key(*scancode) {
                    input::inject_key(
                        WinHwKey {
                            vk: spec.vk,
                            scan: spec.scan,
                            extended: spec.extended,
                        },
                        true,
                    )
                } else {
                    true
                }
            }
            InputAction::KeyUp { scancode } => {
                if let Some(spec) = keymap::hid_to_win_key(*scancode) {
                    input::inject_key(
                        WinHwKey {
                            vk: spec.vk,
                            scan: spec.scan,
                            extended: spec.extended,
                        },
                        false,
                    )
                } else {
                    true
                }
            }
            InputAction::ImeCommit { utf8 } => input::inject_ime_commit(utf8),
        };
        if !injected && !matches!(action, InputAction::MouseMove { .. }) {
            tracing::warn!(
                ?action,
                "Windows SendInput 被系统拦截（目标窗口可能处于管理员/UAC 提权状态，需以管理员或安装系统服务运行 NNRemote）"
            );
        }
    }

    fn release_host_keys(&self, keys: &[WinHwKey]) {
        input::release_keys(keys);
    }

    fn start_host_clipboard(&self, on_text: Arc<dyn Fn(String) + Send + Sync>) {
        self.host_clipboard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .start(move |t| on_text(t));
    }

    fn stop_host_clipboard(&self) {
        self.host_clipboard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stop();
    }

    fn apply_host_clipboard(&self, text: &str) {
        self.host_clipboard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .apply_remote_text(text);
    }

    fn open_remote_window(
        &self,
        window_epoch: u64,
        title: String,
        width: u32,
        height: u32,
        on_event: Arc<dyn Fn(RemoteWindowEvent) + Send + Sync>,
    ) -> Result<(), String> {
        let vk_to_hid = Arc::new(|vk: u16, ext: bool| keymap::win_vk_to_hid(vk, ext));
        let mode = WinViewScaleMode::from_u8(self.ctrl_view_scale_mode.load(Ordering::Relaxed));
        let win = RemoteWin32Window::open(
            window_epoch,
            title,
            width,
            height,
            mode,
            vk_to_hid,
            on_event,
        )?;
        let slot = Arc::new(RemoteWindowSlot {
            window: win,
            decoder: Mutex::new(None),
        });
        self.remote_windows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(window_epoch, slot);
        Ok(())
    }

    fn push_encoded_video_to_window(&self, au: &EncodedAccessUnit) -> bool {
        let slot = {
            let guard = self
                .remote_windows
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.get(&au.window_epoch).cloned()
        };
        let Some(slot) = slot else {
            return true;
        };

        let target_codec = match au.codec {
            VideoCodec::H264_8Bit => WinCodecKind::H264,
            VideoCodec::Hevc8BitMain => WinCodecKind::Hevc,
            // 阶段 2A 保守边界：Windows 控制端不广告也不接受 10-bit / 4:4:4 码流
            VideoCodec::Hevc10BitMain10 | VideoCodec::Hevc8Bit444 | VideoCodec::Hevc10Bit444 => {
                return false
            }
        };
        let mut dec_guard = slot.decoder.lock().unwrap_or_else(|e| e.into_inner());
        let need_new = match dec_guard.as_ref() {
            Some(d) => d.codec() != target_codec,
            None => true,
        };
        if need_new {
            match mf_codec::MfHardwareDecoder::new(
                target_codec,
                au.coded_width as u32,
                au.coded_height as u32,
            ) {
                Ok(d) => *dec_guard = Some(d),
                Err(_) => return false,
            }
        }

        let Some(dec) = dec_guard.as_mut() else {
            return false;
        };
        match dec.decode_annex_b(
            &au.payload,
            au.pts_us,
            au.visible_width as u32,
            au.visible_height as u32,
        ) {
            Ok(frames) => {
                for frame in frames {
                    slot.window.submit_frame(frame);
                }
                true
            }
            Err(_) => {
                dec.flush();
                false
            }
        }
    }

    fn set_remote_cursor(&self, cursor: CursorKind, visible: bool, captured_in_video: bool) {
        let guard = self
            .remote_windows
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for slot in guard.values() {
            slot.window
                .set_cursor_shape(cursor, visible, captured_in_video);
        }
    }

    fn close_remote_window(&self, window_epoch: u64) {
        self.remote_windows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&window_epoch);
    }

    fn close_all_remote_windows(&self) {
        self.remote_windows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    fn start_host_audio(&self, on_pcm: Arc<dyn Fn(u64, u32, u8, Vec<i16>) + Send + Sync>) {
        let mut guard = self.host_audio.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut old) = guard.take() {
            old.stop();
        }
        *guard = Some(WinAudioLoopbackCapture::start(move |pts, sr, ch, pcm| {
            on_pcm(pts, sr, ch, pcm);
        }));
    }

    fn stop_host_audio(&self) {
        let mut guard = self.host_audio.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut old) = guard.take() {
            old.stop();
        }
    }

    fn play_ctrl_audio(&self, pcm: Vec<i16>) {
        self.ctrl_audio
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .enqueue_pcm(pcm);
    }

    fn set_ctrl_audio_muted(&self, muted: bool) {
        self.ctrl_audio
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_muted(muted);
    }

    fn stop_ctrl_audio(&self) {
        self.ctrl_audio
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stop();
    }

    fn start_ctrl_clipboard(&self, on_text: Arc<dyn Fn(String) + Send + Sync>) {
        self.ctrl_clipboard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .start(move |t| on_text(t));
    }

    fn stop_ctrl_clipboard(&self) {
        self.ctrl_clipboard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stop();
    }

    fn apply_ctrl_clipboard(&self, text: &str) {
        self.ctrl_clipboard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .apply_remote_text(text);
    }
}
