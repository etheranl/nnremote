//! Windows 真机平台驱动实现：将 `nn-win-platform` 的 WGC/DXGI 采集、Media Foundation 硬编硬解、
//! 独立任务栏 D3D11 远端窗口、`SendInput` 与隐私剪贴板接入 `AppEngine`。

#![cfg(windows)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use nn_core::{keymap, EncodedAccessUnit, InputAction, ShareScope, StreamPreferences, VideoCodec};
use nn_win_platform::audio::{WinAudioLoopbackCapture, WinAudioPlayer};
use nn_win_platform::autostart;
use nn_win_platform::capture::{CaptureTarget, WinCapturePipeline};
use nn_win_platform::clipboard::WinClipboardSync;
use nn_win_platform::d3d_window::RemoteWin32Window;
use nn_win_platform::win_http;
use nn_win_platform::{
    display_scale, input, mf_codec, window_catalog, CursorKind, EncodedPacket, RemoteWindowEvent,
    WinCodecKind, WinDisplayModesView, WinDisplayScaleView, WinHwKey, WinRect, WinViewScaleMode,
    WinWindowInfo,
};

use crate::app_engine::PlatformDriver;

const MAX_CONCURRENT_CAPTURES: usize = 4;

struct RemoteWindowSlot {
    window: RemoteWin32Window,
    decoder: Mutex<Option<mf_codec::MfHardwareDecoder>>,
}

pub struct WinPlatformDriver {
    captures: Mutex<HashMap<u64, WinCapturePipeline>>,
    remote_windows: Mutex<HashMap<u64, Arc<RemoteWindowSlot>>>,
    host_clipboard: Mutex<WinClipboardSync>,
    ctrl_clipboard: Mutex<WinClipboardSync>,
    host_audio: Mutex<Option<WinAudioLoopbackCapture>>,
    ctrl_audio: Mutex<WinAudioPlayer>,
    host_target_fps: AtomicU32,
    host_show_cursor: AtomicBool,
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
            host_target_fps: AtomicU32::new(60),
            host_show_cursor: AtomicBool::new(false),
            ctrl_view_scale_mode: AtomicU8::new(WinViewScaleMode::Fit.as_u8()),
        }
    }
}

impl PlatformDriver for WinPlatformDriver {
    fn probe_hevc_hardware(&self) -> bool {
        mf_codec::probe_hevc_hardware()
    }

    fn list_windows(&self) -> Vec<WinWindowInfo> {
        window_catalog::enumerate_shareable_windows()
    }

    fn virtual_desktop_rect(&self) -> WinRect {
        input::virtual_desktop_rect()
    }

    fn start_capture(
        &self,
        window_epoch: u64,
        scope: ShareScope,
        codec: WinCodecKind,
        on_packet: Arc<dyn Fn(EncodedPacket) + Send + Sync>,
    ) {
        let mut caps = self.captures.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut old) = caps.remove(&window_epoch) {
            old.stop();
        }
        if caps.len() >= MAX_CONCURRENT_CAPTURES {
            if let Some(&oldest_key) = caps.keys().next() {
                if let Some(mut evicted) = caps.remove(&oldest_key) {
                    evicted.stop();
                }
            }
        }

        let target = match scope {
            ShareScope::SingleWindow { window_id } => CaptureTarget::Window(window_id),
            ShareScope::Display { .. } | ShareScope::AuthorizedApp { .. } => {
                CaptureTarget::PrimaryDisplay
            }
        };
        let fps = self.host_target_fps.load(Ordering::Relaxed).clamp(15, 120);
        let show_cursor = self.host_show_cursor.load(Ordering::Relaxed);
        if let Ok(pipe) =
            WinCapturePipeline::start(target, codec, fps, show_cursor, move |pkt| on_packet(pkt))
        {
            caps.insert(window_epoch, pipe);
        }
    }

    fn stop_capture(&self, window_epoch: u64) {
        let mut caps = self.captures.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut pipe) = caps.remove(&window_epoch) {
            pipe.stop();
        }
    }

    fn stop_all_captures(&self) {
        let mut caps = self.captures.lock().unwrap_or_else(|e| e.into_inner());
        for (_, mut pipe) in caps.drain() {
            pipe.stop();
        }
    }

    fn request_capture_keyframe(&self, window_epoch: u64) {
        let caps = self.captures.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pipe) = caps.get(&window_epoch) {
            pipe.request_keyframe();
        }
    }

    fn set_host_bitrate(&self, bitrate_bps: u32) {
        let caps = self.captures.lock().unwrap_or_else(|e| e.into_inner());
        let per_stream = (bitrate_bps / (caps.len().max(1) as u32)).max(800_000);
        for pipe in caps.values() {
            pipe.set_bitrate(per_stream);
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

    fn set_host_stream_prefs(&self, prefs: StreamPreferences) {
        self.host_target_fps
            .store(prefs.max_fps.clamp(15, 120), Ordering::Relaxed);
        self.host_show_cursor
            .store(prefs.show_remote_cursor, Ordering::Relaxed);
    }

    fn local_client_resolution(&self) -> (u32, u32) {
        display_scale::primary_screen_resolution()
    }

    fn set_remote_view_scale_mode(&self, mode: WinViewScaleMode) {
        self.ctrl_view_scale_mode
            .store(mode.as_u8(), Ordering::Relaxed);
        let guard = self.remote_windows.lock().unwrap_or_else(|e| e.into_inner());
        for slot in guard.values() {
            slot.window.set_view_scale_mode(mode);
        }
    }

    fn set_remote_stats_hud(&self, suffix: &str) {
        let guard = self.remote_windows.lock().unwrap_or_else(|e| e.into_inner());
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

    fn inject_host_input(&self, target_rect: WinRect, target_hwnd: Option<u64>, action: &InputAction) {
        let rect = target_hwnd
            .and_then(window_catalog::get_window_content_rect)
            .unwrap_or(target_rect);

        match action {
            InputAction::MouseMove { norm_x, norm_y } => {
                input::inject_mouse_move(rect, *norm_x, *norm_y);
            }
            InputAction::MouseDown {
                button,
                norm_x,
                norm_y,
            } => {
                input::inject_mouse_button(rect, target_hwnd, *button, true, *norm_x, *norm_y);
            }
            InputAction::MouseUp {
                button,
                norm_x,
                norm_y,
            } => {
                input::inject_mouse_button(rect, target_hwnd, *button, false, *norm_x, *norm_y);
            }
            InputAction::MouseClick {
                button,
                norm_x,
                norm_y,
            } => {
                input::inject_mouse_button(rect, target_hwnd, *button, true, *norm_x, *norm_y);
                input::inject_mouse_button(rect, target_hwnd, *button, false, *norm_x, *norm_y);
            }
            InputAction::Scroll {
                delta_x,
                delta_y,
                norm_x,
                norm_y,
            } => {
                input::inject_scroll(rect, *delta_x, *delta_y, *norm_x, *norm_y);
            }
            InputAction::KeyDown { scancode } => {
                if let Some(spec) = keymap::hid_to_win_key(*scancode) {
                    input::inject_key(
                        WinHwKey {
                            vk: spec.vk,
                            scan: spec.scan,
                            extended: spec.extended,
                        },
                        true,
                    );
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
                    );
                }
            }
            InputAction::ImeCommit { utf8 } => {
                input::inject_ime_commit(utf8);
            }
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
            let guard = self.remote_windows.lock().unwrap_or_else(|e| e.into_inner());
            guard.get(&au.window_epoch).cloned()
        };
        let Some(slot) = slot else {
            return true;
        };

        let target_codec = match au.codec {
            VideoCodec::H264_8Bit => WinCodecKind::H264,
            VideoCodec::Hevc8BitMain | VideoCodec::Hevc10BitMain10 => WinCodecKind::Hevc,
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
        let guard = self.remote_windows.lock().unwrap_or_else(|e| e.into_inner());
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
