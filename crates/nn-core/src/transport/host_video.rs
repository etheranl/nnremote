//! Control-plane authorization. A peer ID, session epoch or window handle alone is never a route.
use super::*;
use crate::abr::auto_window_bitrate_cap_bps;
use crate::media::{clamp_sdr_white_nits, negotiate_video_profile_v2, VideoColorSpace};
use crate::proto::AppliedTargetProfile;
use crate::video_send::{CaptureSpec, Feedback, Lane, Target, MAX_WINDOWS};
use std::sync::atomic::AtomicU64;

static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1 << 32);
pub(super) const RELAY_HARD_CAP_BPS: u32 = 12_000_000;

fn epoch() -> u64 {
    NEXT_EPOCH.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn minor_fps_cap(peer_minor: u16) -> u32 {
    match peer_minor {
        0 => 60,
        1 => 120,
        _ => 144,
    }
}

pub(super) fn minor_bitrate_cap_mbps(peer_minor: u16, host: &CodecCapabilities, peer: &CodecCapabilities) -> u32 {
    if peer_minor < 2 {
        80
    } else {
        host.effective_max_bitrate_mbps()
            .min(peer.effective_max_bitrate_mbps())
            .min(500)
    }
}

pub(super) struct VideoPeer {
    pub id: EndpointId,
    pub granted: PermissionMask,
    pub capabilities: CodecCapabilities,
    pub prefs: StreamPreferences,
    pub load: Arc<Feedback>,
    pub peer_minor: u16,
    pub confirmed: bool,
    /// Wire epoch -> local capture instance.
    pub subscriptions: HashMap<u64, u64>,
    /// Wire epoch -> subscription-time preferred codec hard constraint (e.g. WebRTC H264_8Bit).
    pub preferred_codecs: HashMap<u64, Option<VideoCodec>>,
    /// Wire epoch -> codecs excluded by decode failure reports (RD-056).
    pub excluded_codecs: HashMap<u64, Vec<VideoCodec>>,
    /// Per-connection targeted push channel for gated ControlMsg (e.g. VideoColorState).
    pub color_tx: tokio::sync::mpsc::UnboundedSender<ControlMsg>,
    pub switching: bool,
}

impl VideoPeer {
    pub fn new(
        id: EndpointId,
        granted: PermissionMask,
        mut capabilities: CodecCapabilities,
        peer_minor: u16,
        host_limit: u32,
        color_tx: tokio::sync::mpsc::UnboundedSender<ControlMsg>,
    ) -> Self {
        let confirmed = peer_minor >= 1;
        capabilities.max_fps = capabilities
            .max_fps
            .min(host_limit)
            .min(minor_fps_cap(peer_minor));
        let prefs = StreamPreferences {
            max_fps: 60.min(capabilities.max_fps),
            ..Default::default()
        };
        Self {
            id,
            granted,
            capabilities,
            prefs,
            load: Default::default(),
            peer_minor,
            confirmed,
            subscriptions: HashMap::new(),
            preferred_codecs: HashMap::new(),
            excluded_codecs: HashMap::new(),
            color_tx,
            switching: false,
        }
    }
}

fn denied(reason: &str) -> NnError {
    NnError::Unauthorized(reason.into())
}

fn fallback_codec_chain(
    start: VideoCodec,
    host: &CodecCapabilities,
    ctrl: &CodecCapabilities,
    preferred: Option<VideoCodec>,
    excluded: &[VideoCodec],
) -> Vec<(VideoCodec, VideoColorSpace)> {
    let mut chain = Vec::new();
    let order = [
        (VideoCodec::Hevc10Bit444, VideoColorSpace::Hdr10PqBt2020),
        (VideoCodec::Hevc10BitMain10, VideoColorSpace::Hdr10PqBt2020),
        (VideoCodec::Hevc8Bit444, VideoColorSpace::SdrBt709),
        (VideoCodec::Hevc8BitMain, VideoColorSpace::SdrBt709),
        (VideoCodec::H264_8Bit, VideoColorSpace::SdrBt709),
    ];
    let mut past_start = false;
    for (codec, color) in order {
        if codec == start {
            past_start = true;
            continue;
        }
        if !past_start {
            continue;
        }
        if preferred == Some(VideoCodec::H264_8Bit) && codec != VideoCodec::H264_8Bit {
            continue;
        }
        if excluded.contains(&codec) {
            continue;
        }
        if color == VideoColorSpace::Hdr10PqBt2020 && !(host.hdr10_pq && ctrl.hdr10_pq) {
            continue;
        }
        if host.supports_codec(codec) && ctrl.supports_codec(codec) {
            chain.push((codec, color));
        }
    }
    chain
}

fn intersect_caps(a: &CodecCapabilities, b: &CodecCapabilities) -> CodecCapabilities {
    let min_tier = |x: u32, y: u32, max_a: u32, max_b: u32| -> u32 {
        let ea = if x == 0 { max_a } else { max_a.min(x) };
        let eb = if y == 0 { max_b } else { max_b.min(y) };
        ea.min(eb)
    };
    let max_fps = a.max_fps.min(b.max_fps);
    CodecCapabilities {
        h264_8bit: a.h264_8bit && b.h264_8bit,
        hevc_8bit_main: a.hevc_8bit_main && b.hevc_8bit_main,
        hevc_10bit_main10: a.hevc_10bit_main10 && b.hevc_10bit_main10,
        max_width: a.max_width.min(b.max_width),
        max_height: a.max_height.min(b.max_height),
        max_fps,
        hevc_8bit_444: a.hevc_8bit_444 && b.hevc_8bit_444,
        hevc_10bit_444: a.hevc_10bit_444 && b.hevc_10bit_444,
        hdr10_pq: a.hdr10_pq && b.hdr10_pq,
        max_bitrate_mbps: a
            .effective_max_bitrate_mbps()
            .min(b.effective_max_bitrate_mbps()),
        max_fps_444: min_tier(a.max_fps_444, b.max_fps_444, a.max_fps, b.max_fps),
        max_fps_hdr10: min_tier(a.max_fps_hdr10, b.max_fps_hdr10, a.max_fps, b.max_fps),
    }
}

impl HostState {
    fn peer(&self, sid: u64, required: PermissionMask) -> Result<&VideoPeer> {
        let live = self
            .active_sessions
            .get(&sid)
            .ok_or_else(|| denied("连接已关闭"))?;
        let peer = &live.video;
        if live.conn.close_reason().is_some() || !peer.granted.contains(required) {
            return Err(denied("连接已关闭或当前会话权限不足"));
        }
        self.trust
            .check_inbound(&peer.id, required, now_unix_secs())?;
        Ok(peer)
    }

    pub(super) fn still_authorized(&self, sid: u64) -> bool {
        self.active_sessions
            .get(&sid)
            .is_some_and(|live| self.peer(sid, live.video.granted).is_ok())
    }

    fn instance(&self, scope: ShareScope) -> Result<Option<(u32, u64)>> {
        match scope {
            ShareScope::SingleWindow { window_id } => self
                .windows
                .iter()
                .find(|w| {
                    w.window_id == window_id
                        && window_id != 0
                        && !w.minimized
                        && !w.protected_content
                })
                .map(|w| Some((w.app_pid, w.window_epoch)))
                .ok_or_else(|| denied("窗口已失效或不可共享")),
            ShareScope::Display { .. } => Ok(None),
            ShareScope::AuthorizedApp { .. } => Err(denied("当前主机不支持精确的应用级采集")),
        }
    }

    pub(super) fn route(
        &self,
        sid: u64,
        wire: u64,
        required: PermissionMask,
    ) -> Result<(u64, u64)> {
        let peer = self.peer(sid, required.union(PermissionMask::VIEW))?;
        let id = *peer
            .subscriptions
            .get(&wire)
            .ok_or_else(|| denied("未订阅此窗口"))?;
        let table = self.video_tx.targets.lock().unwrap();
        let t = table
            .get(&id)
            .filter(|t| t.lanes.get(&sid).is_some_and(|l| l.epoch == wire))
            .ok_or_else(|| denied("订阅已失效"))?;
        if t.spec.instance != self.instance(t.spec.scope)? {
            return Err(denied("窗口实例已改变"));
        }
        if required != PermissionMask::VIEW && (!t.available || peer.switching) {
            return Err(denied("窗口正在恢复，输入已暂停"));
        }
        Ok((id, t.geometry()))
    }

    pub(super) fn deliver_input(
        &mut self,
        sid: u64,
        mut stamp: EpochStamp,
        action: &InputAction,
    ) -> Result<()> {
        let (id, geometry) = self.route(sid, stamp.window_epoch, PermissionMask::INPUT)?;
        let now = Instant::now();
        if !self.authority.holds_lease(sid, now) {
            return Err(denied("当前连接未持有输入租约"));
        }
        if geometry != stamp.geometry_epoch {
            let legacy_display_compat = !self.active_sessions[&sid].video.confirmed
                && stamp.geometry_epoch == 1
                && self
                    .video_tx
                    .targets
                    .lock()
                    .unwrap()
                    .get(&id)
                    .is_some_and(|t| matches!(t.spec.scope, ShareScope::Display { .. }));
            if legacy_display_compat {
                stamp.geometry_epoch = geometry;
            } else {
                return Err(denied("当前画面尺寸已变更（geometry_epoch 不匹配）"));
            }
        }
        let peer = &self.active_sessions[&sid].video;
        self.authority
            .register_subscribed_window(stamp.window_epoch, geometry);
        self.authority
            .validate_and_track_input(&peer.id, peer.granted, stamp, action, now)?;
        if let Some(h) = &self.hooks {
            h.on_input(id, geometry, action);
        }
        Ok(())
    }

    fn emit_released_inputs(
        &self,
        keys: &[u32],
        buttons: &[(u64, u64, u8, f32, f32)],
    ) {
        let Some(h) = &self.hooks else {
            return;
        };
        if !keys.is_empty() {
            h.on_release_keys(keys);
        }
        for &(capture_id, geom, button, norm_x, norm_y) in buttons {
            h.on_input(
                capture_id,
                geom,
                &InputAction::MouseUp {
                    button,
                    norm_x,
                    norm_y,
                },
            );
        }
    }

    /// 释放并清账某连接所有指定窗口的按下键盘键与鼠标按键（RD-054）。
    pub(super) fn release_session_window_inputs(&mut self, sid: u64, wires: &[u64]) {
        let mut all_keys = Vec::new();
        let mut all_buttons = Vec::new();
        let subs: HashMap<u64, u64> = self
            .active_sessions
            .get(&sid)
            .map(|l| l.video.subscriptions.clone())
            .unwrap_or_default();
        let table = self.video_tx.targets.lock().unwrap();
        for &wire in wires {
            let (keys, btns) = self.authority.release_window_inputs(wire);
            all_keys.extend(keys);
            if let Some(&capture_id) = subs.get(&wire) {
                let geom = table.get(&capture_id).map_or(1, |t| t.geometry());
                for (b, x, y) in btns {
                    all_buttons.push((capture_id, geom, b, x, y));
                }
            }
        }
        drop(table);
        all_keys.sort_unstable();
        all_keys.dedup();
        self.emit_released_inputs(&all_keys, &all_buttons);
    }

    pub(super) fn release_expired_keys(&mut self) {
        let buttons_raw = if self.authority.release_expired_preview(Instant::now()) {
            self.authority.release_all_pressed_mouse_buttons()
        } else {
            Vec::new()
        };
        let keys = self.authority.release_expired(Instant::now());
        if keys.is_empty() && buttons_raw.is_empty() {
            return;
        }
        let mut resolved = Vec::new();
        let table = self.video_tx.targets.lock().unwrap();
        for (wire, b, x, y) in buttons_raw {
            if let Some(t) = table.values().find(|t| t.lanes.values().any(|l| l.epoch == wire)) {
                resolved.push((t.spec.id, t.geometry(), b, x, y));
            }
        }
        drop(table);
        self.emit_released_inputs(&keys, &resolved);
    }

    pub(super) fn ask_idr(&self, sid: u64, wire: u64) {
        if let Ok((id, _)) = self.route(sid, wire, PermissionMask::VIEW) {
            if let Some(t) = self.video_tx.targets.lock().unwrap().get(&id) {
                if let Some(lane) = t.lanes.get(&sid) {
                    lane.request_idr();
                }
            }
        }
    }

    pub(super) fn detach(&mut self, sid: u64, wire: u64) -> Option<u64> {
        let id = {
            let live = self.active_sessions.get_mut(&sid)?;
            let id = live.video.subscriptions.remove(&wire)?;
            live.video.preferred_codecs.remove(&wire);
            live.video.excluded_codecs.remove(&wire);
            live.active_streams
                .store(live.video.subscriptions.len() as u32, Ordering::Relaxed);
            id
        };
        self.authority.unregister_subscribed_window(wire);
        let (keys, btns) = self.authority.release_window_inputs(wire);
        let mut table = self.video_tx.targets.lock().unwrap();
        let geom = table.get(&id).map_or(1, |t| t.geometry());
        let retired = if let Some(t) = table.get_mut(&id) {
            if let Some(lane) = t.lanes.remove(&sid) {
                lane.close();
            }
            if t.lanes.is_empty() {
                table.remove(&id);
                Some(id)
            } else {
                None
            }
        } else {
            None
        };
        drop(table);
        let resolved: Vec<_> = btns.into_iter().map(|(b, x, y)| (id, geom, b, x, y)).collect();
        self.emit_released_inputs(&keys, &resolved);
        retired
    }

    pub(super) fn stop_routes(&mut self, sid: u64) -> Vec<u64> {
        let Some(live) = self.active_sessions.get(&sid) else {
            return vec![];
        };
        let keys: Vec<_> = live.video.subscriptions.keys().copied().collect();
        keys.into_iter()
            .filter_map(|wire| self.detach(sid, wire))
            .collect()
    }

    /// A stale producer callback cannot reopen a removed/protected window.
    pub fn update_windows(&mut self, windows: Vec<WindowNode>) {
        self.windows = windows;
        let mut targets = self.video_tx.targets.lock().unwrap();
        let mut release: Vec<(u64, u64, u64)> = Vec::new();
        for target in targets.values_mut() {
            if matches!(target.spec.scope, ShareScope::SingleWindow { .. }) {
                let blocked = self.instance(target.spec.scope).ok() != Some(target.spec.instance);
                target.set_catalog_blocked(blocked);
                if blocked {
                    let geom = target.geometry();
                    release.extend(target.lanes.values().map(|l| (l.epoch, target.spec.id, geom)));
                }
            }
        }
        drop(targets);
        for (wire, capture_id, geom) in release {
            let (keys, btns) = self.authority.release_window_inputs(wire);
            let resolved: Vec<_> = btns
                .into_iter()
                .map(|(b, x, y)| (capture_id, geom, b, x, y))
                .collect();
            self.emit_released_inputs(&keys, &resolved);
        }
    }

    pub fn revoke_controller(&mut self, id: &EndpointId) -> bool {
        let changed = self.trust.revoke_controller(id);
        let sessions: Vec<_> = self
            .active_sessions
            .iter()
            .filter_map(|(&sid, live)| (live.video.id == *id).then_some(sid))
            .collect();
        for sid in sessions {
            self.disconnect_session(sid);
        }
        changed
    }

    /// 返回 `(user_manual_cap_bps, auto_ceiling_bps)`，供 `abr_task` 动态更新自动上限而不误触手动 75% 跳升（RD-023）。
    pub(super) fn connection_bitrate_limits(&self, sid: u64, is_relay: bool) -> Option<(u32, u32)> {
        let peer = self.peer(sid, PermissionMask::VIEW).ok()?;
        let neg_max_bps = minor_bitrate_cap_mbps(
            peer.peer_minor,
            &self.host_capabilities,
            &peer.capabilities,
        )
        .saturating_mul(1_000_000);
        let mut conn_hard_cap = neg_max_bps;
        if is_relay {
            conn_hard_cap = conn_hard_cap.min(RELAY_HARD_CAP_BPS);
        }
        let user_cap = peer.prefs.max_bitrate_mbps.saturating_mul(1_000_000);
        if user_cap > 0 {
            let clamped_user = user_cap.min(conn_hard_cap);
            return Some((clamped_user, clamped_user));
        }
        let table = self.video_tx.targets.lock().unwrap();
        let sum_caps: u64 = peer
            .subscriptions
            .values()
            .filter_map(|id| table.get(id))
            .map(|t| u64::from(auto_window_bitrate_cap_bps(&t.spec.profile)))
            .sum();
        let auto_ceiling = if sum_caps == 0 {
            25_000_000u32.min(conn_hard_cap)
        } else {
            sum_caps.min(u64::from(conn_hard_cap)) as u32
        };
        Some((0, auto_ceiling))
    }

    /// 异构多窗权重封顶分配 + 总暴露流量（含 RS-FEC）预留 + 共享目标中继慢路单路限流（RD-023）。
    pub(super) fn budgets(
        &self,
        sid: u64,
        bps: u32,
        is_relay: bool,
        fec_pct: u8,
    ) -> Vec<(u64, u32)> {
        let Ok(peer) = self.peer(sid, PermissionMask::VIEW) else {
            return Vec::new();
        };
        let table = self.video_tx.targets.lock().unwrap();
        let active: Vec<(u64, u32)> = peer
            .subscriptions
            .values()
            .filter_map(|&id| {
                let target = table.get(&id)?;
                // A legacy bitrate hook has no target parameter. Never let it reach another stream.
                if !peer.confirmed && table.len() != 1 {
                    return None;
                }
                Some((id, auto_window_bitrate_cap_bps(&target.spec.profile)))
            })
            .collect();
        if active.is_empty() {
            return Vec::new();
        }
        let neg_max_bps = minor_bitrate_cap_mbps(
            peer.peer_minor,
            &self.host_capabilities,
            &peer.capabilities,
        )
        .saturating_mul(1_000_000);
        let user_cap = peer.prefs.max_bitrate_mbps.saturating_mul(1_000_000);
        let mut conn_cap = if user_cap == 0 {
            neg_max_bps
        } else {
            user_cap.min(neg_max_bps)
        };
        if is_relay {
            conn_cap = conn_cap.min(RELAY_HARD_CAP_BPS);
        }
        // 开启 RS-FEC 时，对受硬上限约束的路径按总暴露系数 (reliable + data_copy + parity) 预留净编码码率
        let effective_conn = if fec_pct > 0 {
            let exposed_factor = 200u64 + u64::from(fec_pct);
            let fec_reserved_cap = ((u64::from(conn_cap) * 100) / exposed_factor) as u32;
            bps.min(fec_reserved_cap.max(500_000))
        } else {
            bps.min(conn_cap)
        };
        let path_hard_cap = if is_relay {
            if fec_pct > 0 {
                ((u64::from(RELAY_HARD_CAP_BPS) * 100) / (200u64 + u64::from(fec_pct))) as u32
            } else {
                RELAY_HARD_CAP_BPS
            }
        } else {
            0
        };
        let sum_caps: u64 = active.iter().map(|&(_, c)| u64::from(c)).sum::<u64>().max(1);
        active
            .into_iter()
            .filter_map(|(id, win_cap)| {
                let target = table.get(&id)?;
                if let Some(lane) = target.lanes.get(&sid) {
                    lane.set_path_hard_cap(path_hard_cap);
                }
                let share = ((u64::from(effective_conn) * u64::from(win_cap)) / sum_caps) as u32;
                let per_win_ceiling = if user_cap == 0 {
                    win_cap
                } else {
                    win_cap.max(user_cap.min(conn_cap))
                };
                let budgeted = share.min(per_win_ceiling).max(500_000);
                target.budget(sid, budgeted).map(|rate| (id, rate))
            })
            .collect()
    }

    pub(super) fn has_backlog(&self, sid: u64) -> bool {
        self.video_tx
            .targets
            .lock()
            .unwrap()
            .values()
            .any(|t| t.lanes.get(&sid).is_some_and(|l| l.busy()))
    }

    /// 逐连接门控推送 `ControlMsg::VideoColorState`（严禁全局 push_tx 广播！）：
    /// 发送前同时校验：① peer_minor >= 2；② 当前持有 VIEW 权限；③ 存在匹配 window_epoch 的活动订阅。
    pub(super) fn send_gated_color_state_for_target(
        &self,
        capture_id: u64,
        codec_config_gen: u32,
        color_space: VideoColorSpace,
        max_luminance_nits: u16,
        sdr_white_nits: u16,
    ) {
        let table = self.video_tx.targets.lock().unwrap();
        let Some(target) = table.get(&capture_id) else {
            return;
        };
        let recipients: Vec<(u64, u64)> = target
            .lanes
            .iter()
            .map(|(&sid, lane)| (sid, lane.epoch))
            .collect();
        drop(table);

        for (sid, wire_epoch) in recipients {
            let Ok(peer) = self.peer(sid, PermissionMask::VIEW) else {
                continue;
            };
            if peer.peer_minor < 2 {
                continue;
            }
            if peer.subscriptions.get(&wire_epoch) != Some(&capture_id) {
                continue;
            }
            let _ = peer.color_tx.send(ControlMsg::VideoColorState {
                window_epoch: wire_epoch,
                codec_config_gen,
                color_space,
                max_luminance_nits,
                sdr_white_nits: clamp_sdr_white_nits(sdr_white_nits),
            });
        }
    }
}

/// Uncommitted shadow captures are torn down even when a slow driver returns after cancellation.
struct Prepared {
    hooks: Option<Arc<dyn HostHooks>>,
    specs: Vec<CaptureSpec>,
    committed: bool,
}

impl Drop for Prepared {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if let Some(h) = &self.hooks {
            for spec in &self.specs {
                h.cancel_prepared_capture(spec.id);
            }
        }
    }
}

impl Prepared {
    async fn start(
        hooks: Option<Arc<dyn HostHooks>>,
        specs: Vec<CaptureSpec>,
        limit: Duration,
    ) -> Result<Self> {
        let staged = Self {
            hooks,
            specs,
            committed: false,
        };
        if staged.specs.is_empty() || staged.hooks.is_none() {
            return Ok(staged);
        }
        let mut cancel = Self {
            hooks: staged.hooks.clone(),
            specs: staged.specs.clone(),
            committed: false,
        };
        let init = tokio::task::spawn_blocking(move || {
            let h = staged.hooks.as_ref().unwrap();
            std::thread::scope(|threads| {
                let workers: Vec<_> = staged
                    .specs
                    .iter()
                    .map(|spec| threads.spawn(move || h.prepare_capture(spec)))
                    .collect();
                for worker in workers {
                    worker
                        .join()
                        .map_err(|_| NnError::Transport("采集器启动失败".into()))??;
                }
                Ok::<(), NnError>(())
            })?;
            Ok::<Self, NnError>(staged)
        });
        let result = tokio::time::timeout(limit, init)
            .await
            .map_err(|_| NnError::Transport("目标未能在时限内产生可解码关键帧".into()))?
            .map_err(|_| NnError::Transport("采集准备任务异常退出".into()))?;
        cancel.committed = true;
        result
    }

    fn commit(&self, mut apply: impl FnMut() -> Result<()>) -> Result<()> {
        if let Some(h) = &self.hooks {
            if !self.specs.is_empty() {
                return h.commit_prepared(&self.specs, &mut apply);
            }
        }
        apply()
    }
}

pub(super) async fn subscribe(
    state: &Arc<Mutex<HostState>>,
    sid: u64,
    scope: ShareScope,
    preferred: Option<VideoCodec>,
) -> Result<(u64, u64, NegotiatedVideoProfile)> {
    let (mut spec, existing, hooks, permit, load, fallbacks) = {
        let st = state.lock().await;
        let peer = st.peer(sid, PermissionMask::VIEW)?;
        let instance = st.instance(scope)?;
        let display = st
            .hooks
            .as_ref()
            .map(|h| h.query_target_display_state(scope))
            .unwrap_or_default();
        let mut profile = negotiate_video_profile_v2(
            &st.host_capabilities,
            &peer.capabilities,
            &peer.prefs,
            display.hdr_active,
            preferred,
            &[],
            peer.peer_minor,
        )?;
        profile.max_fps = profile.max_fps.min(peer.prefs.max_fps);
        if display.sdr_white_nits > 0 {
            profile.sdr_white_nits = clamp_sdr_white_nits(display.sdr_white_nits);
        }
        profile.max_luminance_nits = display.max_luminance_nits;

        let fallbacks = fallback_codec_chain(
            profile.codec,
            &st.host_capabilities,
            &peer.capabilities,
            preferred,
            &[],
        );

        let table = st.video_tx.targets.lock().unwrap();
        let shared = table.values().find(|t| t.spec.scope == scope);
        if !st
            .hooks
            .as_ref()
            .is_some_and(|h| h.verifies_video_profile())
            && shared.is_none()
            && (table.len() >= 4 || table.values().any(|t| t.spec.prefs != peer.prefs))
        {
            return Err(denied("该主机的采集资源或全局配置与本次请求冲突"));
        }
        if let Some(t) = shared {
            if t.spec.instance != instance || !t.available {
                return Err(denied("采集实例已失效或正在恢复"));
            }
            if let Some(route) = t.lanes.get(&sid) {
                return Ok((route.epoch, t.geometry(), t.spec.profile.clone()));
            }
            // 允许新订阅加入已有且兼容的共享编码（例如已回落 H.264 或 4:2:0 的共享流）
            let shared_ok = peer.capabilities.supports_codec(t.spec.profile.codec)
                && (preferred != Some(VideoCodec::H264_8Bit)
                    || t.spec.profile.codec == VideoCodec::H264_8Bit)
                && (t.spec.profile.color_space == VideoColorSpace::SdrBt709
                    || (peer.peer_minor >= 2 && peer.capabilities.hdr10_pq && peer.prefs.prefer_hdr))
                && t.spec.profile.max_fps <= profile.max_fps
                && t.spec.profile.max_width <= profile.max_width
                && t.spec.profile.max_height <= profile.max_height
                && t.spec.prefs == peer.prefs;
            if shared_ok {
                profile = t.spec.profile.clone();
            } else if t.spec.profile != profile || t.spec.prefs != peer.prefs {
                return Err(denied("该目标正使用不同的编码参数"));
            }
        }
        if peer.subscriptions.len() >= MAX_WINDOWS {
            return Err(denied("连接订阅数量已达上限"));
        }
        if peer.prefs.max_bitrate_mbps > 0
            && 2 * peer.prefs.max_bitrate_mbps < (peer.subscriptions.len() + 1) as u32
        {
            return Err(denied("当前连接的码率预算不足以增加窗口"));
        }
        let permit = st
            .video_tx
            .capacity
            .clone()
            .try_acquire_owned()
            .map_err(|_| denied("主机视频预算不足"))?;
        let spec = CaptureSpec {
            id: shared.map_or_else(epoch, |t| t.spec.id),
            scope,
            instance,
            profile,
            prefs: peer.prefs,
        };
        (
            spec,
            shared.is_some(),
            st.hooks.clone(),
            permit,
            peer.load.clone(),
            fallbacks,
        )
    };

    let start = Instant::now();
    let limit = Duration::from_millis(3500);
    let mut staged = Prepared::start(
        hooks.clone(),
        if existing { vec![] } else { vec![spec.clone()] },
        limit,
    )
    .await;

    if !existing {
        for (fb_codec, fb_color) in fallbacks {
            if staged.is_ok() || start.elapsed() >= limit {
                break;
            }
            if !matches!(staged, Err(NnError::Transport(_))) {
                break;
            }
            {
                let st = state.lock().await;
                let peer = st.peer(sid, PermissionMask::VIEW)?;
                if st.instance(scope)? != spec.instance || peer.prefs != spec.prefs {
                    return Err(denied("准备期间目标已改变"));
                }
                let tier_cap = st
                    .host_capabilities
                    .effective_tier_fps(fb_codec, fb_color)
                    .min(peer.capabilities.effective_tier_fps(fb_codec, fb_color))
                    .min(peer.prefs.max_fps);
                spec.id = epoch();
                spec.profile.codec = fb_codec;
                spec.profile.color_space = fb_color;
                spec.profile.max_fps = tier_cap.max(1);
            }
            staged = Prepared::start(
                hooks.clone(),
                vec![spec.clone()],
                limit.saturating_sub(start.elapsed()),
            )
            .await;
        }
    }

    let mut staged = staged?;
    let wire = epoch();
    let lane = Lane::new(wire, load, permit);
    let (geometry, conn, first) = {
        let mut st = state.lock().await;
        let peer = st.peer(sid, PermissionMask::VIEW)?;
        if peer.subscriptions.len() >= MAX_WINDOWS
            || peer.switching
            || peer.prefs != spec.prefs
            || st.instance(scope)? != spec.instance
        {
            return Err(denied("准备期间目标或偏好已改变"));
        }
        let mut first = false;
        let mut geom = 0;
        staged.commit(|| {
            let mut table = st.video_tx.targets.lock().unwrap();
            first = table.is_empty();
            if !existing
                && !hooks.as_ref().is_some_and(|h| h.verifies_video_profile())
                && (table.len() >= 4 || table.values().any(|t| t.spec.prefs != spec.prefs))
            {
                return Err(denied("采集准备期间全局配置已改变"));
            }
            if existing {
                if !table
                    .get(&spec.id)
                    .is_some_and(|t| t.available && t.spec == spec)
                {
                    return Err(denied("共享采集已结束"));
                }
            } else {
                if table.values().any(|t| t.spec.scope == scope) {
                    return Err(denied("目标正在被其他连接订阅，请重试"));
                }
                table.insert(spec.id, Target::new(spec.clone(), hooks.as_ref()));
            }
            let t = table.get_mut(&spec.id).unwrap();
            t.attach(sid, lane.clone());
            geom = t.geometry();
            Ok(())
        })?;
        st.authority.register_subscribed_window(wire, geom);
        let live = st.active_sessions.get_mut(&sid).unwrap();
        live.video.subscriptions.insert(wire, spec.id);
        live.video.preferred_codecs.insert(wire, preferred);
        live.active_streams
            .store(live.video.subscriptions.len() as u32, Ordering::Relaxed);
        (geom, live.conn.clone(), first)
    };
    staged.committed = true;
    if !existing {
        if let Some(h) = hooks {
            if first && !h.verifies_video_profile() {
                h.on_set_stream_preferences(spec.prefs);
            }
            h.activate_capture(&spec);
        }
    }
    lane.start(conn);
    Ok((wire, geometry, spec.profile))
}

pub(super) async fn preferences(
    state: &Arc<Mutex<HostState>>,
    sid: u64,
    requested: StreamPreferences,
) -> (bool, StreamPreferences, Vec<AppliedTargetProfile>) {
    let (old, desired, previous, replacements, hooks, legacy, peer_minor, peer_caps, host_caps) = {
        let mut st = state.lock().await;
        let Some(live) = st.active_sessions.get(&sid) else {
            return (false, StreamPreferences::default(), Vec::new());
        };
        let peer = &live.video;
        let old = peer.prefs;
        let peer_minor = peer.peer_minor;
        let peer_caps = peer.capabilities.clone();
        let host_caps = st.host_capabilities.clone();
        if st
            .peer(sid, PermissionMask::INPUT.union(PermissionMask::VIEW))
            .is_err()
            || !st.authority.holds_lease(sid, Instant::now())
        {
            return (false, old, Vec::new());
        }
        let limit = peer.capabilities.max_fps;
        if limit == 0 {
            return (false, old, Vec::new());
        }
        let fps_ceiling = minor_fps_cap(peer_minor);
        let requested_fps = match requested.max_fps {
            0 => 60,
            n => n.clamp(15, fps_ceiling),
        };
        let br_ceiling = minor_bitrate_cap_mbps(peer_minor, &host_caps, &peer_caps);
        let desired = StreamPreferences {
            max_fps: requested_fps.min(limit),
            max_bitrate_mbps: requested.max_bitrate_mbps.min(br_ceiling),
            show_remote_cursor: requested.show_remote_cursor,
            prefer_444: peer_minor >= 2 && requested.prefer_444,
            prefer_hdr: peer_minor >= 2 && requested.prefer_hdr,
        };
        // 若用户显式请求了 HDR 或 4:4:4，但双端硬件不支持（或旧协议不支持），直接拒绝让 UI 回弹
        if requested.prefer_444
            && (!desired.prefer_444
                || !((host_caps.hevc_8bit_444 && peer_caps.hevc_8bit_444)
                    || (host_caps.hevc_10bit_444 && peer_caps.hevc_10bit_444)))
        {
            return (false, old, Vec::new());
        }
        if requested.prefer_hdr
            && (!desired.prefer_hdr || !(host_caps.hdr10_pq && peer_caps.hdr10_pq))
        {
            return (false, old, Vec::new());
        }
        if desired.max_bitrate_mbps > 0
            && 2 * desired.max_bitrate_mbps < peer.subscriptions.len() as u32
        {
            return (false, old, Vec::new());
        }
        if old == desired {
            let targets = {
                let table = st.video_tx.targets.lock().unwrap();
                peer.subscriptions
                    .iter()
                    .filter_map(|(&wire, id)| {
                        let t = table.get(id)?;
                        Some(AppliedTargetProfile {
                            window_epoch: wire,
                            codec_config_gen: t.current_config_gen(),
                            profile: t.spec.profile.clone(),
                        })
                    })
                    .collect()
            };
            return (true, old, targets);
        }
        let legacy = !st
            .hooks
            .as_ref()
            .is_some_and(|h| h.verifies_video_profile());
        let mut previous = Vec::new();
        let mut replacements = Vec::new();
        let mut wires_to_release = Vec::new();
        {
            let table = st.video_tx.targets.lock().unwrap();
            if legacy && !table.is_empty() {
                return (false, old, Vec::new());
            }
            for (&wire, id) in &peer.subscriptions {
                let Some(t) = table.get(id) else {
                    return (false, old, Vec::new());
                };
                if t.lanes.len() != 1 {
                    return (false, old, Vec::new());
                }
                // 若旧流已因窗口失效中断，只要窗口现已重新合法，允许恢复构建
                let inst_ok = st.instance(t.spec.scope).ok() == Some(t.spec.instance);
                if !t.available && !inst_ok {
                    return (false, old, Vec::new());
                }
                let display = st
                    .hooks
                    .as_ref()
                    .map(|h| h.query_target_display_state(t.spec.scope))
                    .unwrap_or_default();
                let preferred = peer.preferred_codecs.get(&wire).copied().flatten();
                let excluded = peer
                    .excluded_codecs
                    .get(&wire)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let Ok(mut next_profile) = negotiate_video_profile_v2(
                    &host_caps,
                    &peer_caps,
                    &desired,
                    display.hdr_active,
                    preferred,
                    excluded,
                    peer_minor,
                ) else {
                    return (false, old, Vec::new());
                };
                next_profile.max_fps = next_profile.max_fps.min(desired.max_fps);
                if display.sdr_white_nits > 0 {
                    next_profile.sdr_white_nits = clamp_sdr_white_nits(display.sdr_white_nits);
                }
                next_profile.max_luminance_nits = display.max_luminance_nits;

                let mut new = t.spec.clone();
                new.id = epoch();
                new.profile = next_profile;
                new.prefs = desired;
                previous.push((wire, t.spec.clone(), t.geometry(), t.available));
                replacements.push((wire, preferred, excluded.to_vec(), new));
                wires_to_release.push(wire);
            }
        }
        // RD-054: 进入 switching 暂停输入前，释放并清账所有已按下键盘键与鼠标按键，杜绝粘键/拖死
        st.release_session_window_inputs(sid, &wires_to_release);
        st.active_sessions.get_mut(&sid).unwrap().video.switching = true;
        (
            old,
            desired,
            previous,
            replacements,
            st.hooks.clone(),
            legacy,
            peer_minor,
            peer_caps,
            host_caps,
        )
    };

    // 影子准备超时放宽至 2500ms，支持有界编码回退链（4:4:4 -> 4:2:0 -> H.264）
    let start = Instant::now();
    let limit = Duration::from_millis(2500);
    let initial_specs: Vec<CaptureSpec> = replacements.iter().map(|r| r.3.clone()).collect();
    let mut staged = Prepared::start(hooks.clone(), initial_specs, limit).await;

    // 若首次准备失败（如高阶 4:4:4/HDR10 编码器在当前分辨率/显存下不可用），尝试单步有界回退整组准备
    if staged.is_err() && start.elapsed() < limit && !replacements.is_empty() {
        let mut candidate_sets: Vec<Vec<CaptureSpec>> = Vec::new();
        let max_fallbacks = 3usize;
        for step in 0..max_fallbacks {
            let mut next_group = Vec::with_capacity(replacements.len());
            let mut changed = false;
            for &(_, preferred, ref excluded, ref base_spec) in &replacements {
                let chain = fallback_codec_chain(
                    base_spec.profile.codec,
                    &host_caps,
                    &peer_caps,
                    preferred,
                    excluded,
                );
                let mut alt = base_spec.clone();
                if let Some(&(fb_codec, fb_color)) = chain.get(step) {
                    let tier_cap = host_caps
                        .effective_tier_fps(fb_codec, fb_color)
                        .min(peer_caps.effective_tier_fps(fb_codec, fb_color))
                        .min(desired.max_fps);
                    alt.id = epoch();
                    alt.profile.codec = fb_codec;
                    alt.profile.color_space = fb_color;
                    alt.profile.max_fps = tier_cap.max(1);
                    changed = true;
                } else {
                    alt.id = epoch();
                }
                next_group.push(alt);
            }
            if changed {
                candidate_sets.push(next_group);
            }
        }
        for group in candidate_sets {
            if staged.is_ok() || start.elapsed() >= limit {
                break;
            }
            staged = Prepared::start(
                hooks.clone(),
                group,
                limit.saturating_sub(start.elapsed()),
            )
            .await;
        }
    }

    let (mut staged, retired, applied_targets, final_prefs) = {
        let mut st = state.lock().await;
        let Some(live) = st.active_sessions.get_mut(&sid) else {
            return (false, old, Vec::new());
        };
        live.video.switching = false;
        let Ok(mut staged) = staged else {
            return (false, old, Vec::new());
        };
        if live.video.subscriptions.len() != previous.len() || live.video.prefs != old {
            return (false, old, Vec::new());
        }
        if st
            .peer(sid, PermissionMask::INPUT.union(PermissionMask::VIEW))
            .is_err()
            || !st.authority.holds_lease(sid, Instant::now())
        {
            return (false, old, Vec::new());
        }
        let mut retired = Vec::new();
        let mut applied_targets = Vec::new();
        let committed = staged.commit(|| {
            let mut table = st.video_tx.targets.lock().unwrap();
            if legacy && !table.is_empty() {
                return Err(denied("旧平台已有活动采集"));
            }
            if previous.iter().any(|(_, spec, geom, was_avail)| {
                !table.get(&spec.id).is_some_and(|t| {
                    (!*was_avail || t.available)
                        && t.spec == *spec
                        && t.geometry() == *geom
                        && t.lanes.len() == 1
                        && t.lanes.contains_key(&sid)
                }) || st.instance(spec.scope).ok() != Some(spec.instance)
            }) {
                return Err(denied("准备期间采集目标已变更"));
            }
            for ((_, prior, _, _), new) in previous.iter().zip(&staged.specs) {
                let mut target = table.remove(&prior.id).unwrap();
                let replacement = target.replace(Target::new(new.clone(), hooks.as_ref()));
                let wire = replacement.lanes[&sid].epoch;
                let cfg_gen = replacement.next_wire_config_gen_hint();
                applied_targets.push(AppliedTargetProfile {
                    window_epoch: wire,
                    codec_config_gen: cfg_gen,
                    profile: new.profile.clone(),
                });
                table.insert(new.id, replacement);
                retired.push((wire, prior.id, new.id));
            }
            Ok(())
        });
        if committed.is_err() {
            return (false, old, Vec::new());
        }
        let effective_prefs = if applied_targets.is_empty() {
            desired
        } else {
            StreamPreferences {
                max_fps: applied_targets
                    .iter()
                    .map(|t| t.profile.max_fps)
                    .max()
                    .unwrap_or(desired.max_fps),
                max_bitrate_mbps: desired.max_bitrate_mbps,
                show_remote_cursor: desired.show_remote_cursor,
                prefer_444: peer_minor >= 2
                    && applied_targets.iter().any(|t| t.profile.codec.is_444()),
                prefer_hdr: peer_minor >= 2
                    && (desired.prefer_hdr
                        && (applied_targets
                            .iter()
                            .any(|t| t.profile.color_space == VideoColorSpace::Hdr10PqBt2020)
                            || desired.prefer_hdr)),
            }
        };
        let peer = &mut st.active_sessions.get_mut(&sid).unwrap().video;
        for &(wire, _, new) in &retired {
            peer.subscriptions.insert(wire, new);
        }
        peer.prefs = effective_prefs;
        peer.load
            .bitrate_cap
            .store(effective_prefs.max_bitrate_mbps * 1_000_000, Ordering::Relaxed);
        staged.committed = true;
        (staged, retired, applied_targets, effective_prefs)
    };
    if let Some(h) = hooks {
        for spec in staged.specs.drain(..) {
            h.activate_capture(&spec);
        }
        for (_, id, _) in retired {
            h.on_unsubscribe(id);
        }
    }
    (true, final_prefs, applied_targets)
}

/// RD-056: 接收控制端按 VIEW 权限上报的当前代连续异步硬解失败，执行 5 步校验、排除集更新与共同交集自主降级。
/// 若交集为空或无法协同降级，仅终止该受影响订阅并返回 `Err(reason)` 供调用方向控制端回报终态错误。
pub(super) async fn handle_decode_failure(
    state: &Arc<Mutex<HostState>>,
    sid: u64,
    wire_epoch: u64,
    failed_config_gen: u32,
    failed_codec: VideoCodec,
) -> Result<()> {
    let plan = {
        let mut st = state.lock().await;
        // 1. 复核连接身份与当前 VIEW 权限
        let _ = st.peer(sid, PermissionMask::VIEW)?;
        let Some(&capture_id) = st
            .active_sessions
            .get(&sid)
            .and_then(|l| l.video.subscriptions.get(&wire_epoch))
        else {
            return Ok(());
        };
        // 2. 核对活跃订阅及当前线配置代（迟到的旧代报告直接去重忽略）
        let (prior_spec, prior_geom, subscribers) = {
            let table = st.video_tx.targets.lock().unwrap();
            let Some(t) = table.get(&capture_id) else {
                return Ok(());
            };
            if t.lanes.get(&sid).map(|l| l.epoch) != Some(wire_epoch) {
                return Ok(());
            }
            let current_gen = t.current_config_gen();
            if current_gen > 0 && failed_config_gen != current_gen {
                return Ok(());
            }
            if t.spec.profile.codec != failed_codec {
                return Ok(());
            }
            let subs: Vec<(u64, u64)> = t
                .lanes
                .iter()
                .map(|(&s, l)| (s, l.epoch))
                .collect();
            (t.spec.clone(), t.geometry(), subs)
        };
        // 3. 将 failed_codec 加入该订阅的会话级排除集
        if let Some(live) = st.active_sessions.get_mut(&sid) {
            let list = live.video.excluded_codecs.entry(wire_epoch).or_default();
            if !list.contains(&failed_codec) {
                list.push(failed_codec);
            }
        }
        // 4. 按该目标所有在线订阅扣除各自 excluded_codecs 后的共同剩余能力交集重协商
        let mut common_caps = st.host_capabilities.clone();
        let mut common_minor = PROTOCOL_MINOR;
        let mut all_prefer_444 = true;
        let mut all_prefer_hdr = true;
        let mut min_fps = prior_spec.profile.max_fps;
        let mut common_preferred: Option<VideoCodec> = None;
        let mut union_excluded: Vec<VideoCodec> = Vec::new();
        for &(sub_sid, sub_wire) in &subscribers {
            let Some(live) = st.active_sessions.get(&sub_sid) else {
                continue;
            };
            common_caps = intersect_caps(&common_caps, &live.video.capabilities);
            common_minor = common_minor.min(live.video.peer_minor);
            all_prefer_444 &= live.video.prefs.prefer_444;
            all_prefer_hdr &= live.video.prefs.prefer_hdr;
            min_fps = min_fps.min(live.video.prefs.max_fps);
            if live.video.preferred_codecs.get(&sub_wire).copied().flatten()
                == Some(VideoCodec::H264_8Bit)
            {
                common_preferred = Some(VideoCodec::H264_8Bit);
            }
            if let Some(ex) = live.video.excluded_codecs.get(&sub_wire) {
                for &c in ex {
                    if !union_excluded.contains(&c) {
                        union_excluded.push(c);
                    }
                }
            }
        }
        let display = st
            .hooks
            .as_ref()
            .map(|h| h.query_target_display_state(prior_spec.scope))
            .unwrap_or_default();
        let common_prefs = StreamPreferences {
            max_fps: min_fps,
            max_bitrate_mbps: prior_spec.prefs.max_bitrate_mbps,
            show_remote_cursor: prior_spec.prefs.show_remote_cursor,
            prefer_444: all_prefer_444,
            prefer_hdr: all_prefer_hdr,
        };
        let negotiated = negotiate_video_profile_v2(
            &st.host_capabilities,
            &common_caps,
            &common_prefs,
            display.hdr_active,
            common_preferred,
            &union_excluded,
            common_minor,
        );
        match negotiated {
            Ok(mut next_profile) => {
                next_profile.max_fps = next_profile.max_fps.min(min_fps).max(1);
                if display.sdr_white_nits > 0 {
                    next_profile.sdr_white_nits = clamp_sdr_white_nits(display.sdr_white_nits);
                }
                next_profile.max_luminance_nits = display.max_luminance_nits;
                let mut next_spec = prior_spec.clone();
                next_spec.id = epoch();
                next_spec.profile = next_profile;
                Some((prior_spec, prior_geom, next_spec, st.hooks.clone()))
            }
            Err(_) => {
                // 5. 共同交集为空：仅终止该受影响订阅，绝不无限重请坏 IDR 或破坏其他健康订阅
                let retired = st.detach(sid, wire_epoch);
                let hooks = st.hooks.clone();
                drop(st);
                if let (Some(id), Some(h)) = (retired, hooks) {
                    h.on_unsubscribe(id);
                }
                return Err(NnError::Protocol(format!(
                    "解码器连续失败且无可用回退编码（已排除 {failed_codec:?}），已终止该窗口订阅"
                )));
            }
        }
    };

    let Some((prior_spec, prior_geom, next_spec, hooks)) = plan else {
        return Ok(());
    };
    let staged = Prepared::start(hooks.clone(), vec![next_spec.clone()], Duration::from_millis(2500)).await;
    let Ok(mut staged) = staged else {
        let (retired, h) = {
            let mut st = state.lock().await;
            (st.detach(sid, wire_epoch), st.hooks.clone())
        };
        if let (Some(id), Some(h)) = (retired, h) {
            h.on_unsubscribe(id);
        }
        return Err(NnError::Protocol("降级编码器启动失败，已终止该窗口订阅".into()));
    };

    let committed_info = {
        let mut st = state.lock().await;
        let mut updated_lanes: Vec<(u64, u64)> = Vec::new();
        let mut next_cfg_gen = 0u32;
        let res = staged.commit(|| {
            let mut table = st.video_tx.targets.lock().unwrap();
            let Some(existing) = table.get(&prior_spec.id) else {
                return Err(denied("降级期间采集目标已结束"));
            };
            if existing.spec != prior_spec || existing.geometry() != prior_geom {
                return Err(denied("降级期间采集目标已变更"));
            }
            let mut old = table.remove(&prior_spec.id).unwrap();
            let replacement = old.replace(Target::new(next_spec.clone(), hooks.as_ref()));
            next_cfg_gen = replacement.next_wire_config_gen_hint();
            for (&sub_sid, lane) in &replacement.lanes {
                updated_lanes.push((sub_sid, lane.epoch));
            }
            table.insert(next_spec.id, replacement);
            Ok(())
        });
        if res.is_err() {
            return Ok(());
        }
        for (sub_sid, sub_wire) in updated_lanes {
            if let Some(live) = st.active_sessions.get_mut(&sub_sid) {
                live.video.subscriptions.insert(sub_wire, next_spec.id);
            }
        }
        st.send_gated_color_state_for_target(
            next_spec.id,
            next_cfg_gen,
            next_spec.profile.color_space,
            next_spec.profile.max_luminance_nits,
            next_spec.profile.sdr_white_nits,
        );
        staged.committed = true;
        Some(prior_spec.id)
    };
    if let (Some(old_id), Some(h)) = (committed_info, hooks) {
        h.activate_capture(&next_spec);
        h.on_unsubscribe(old_id);
    }
    Ok(())
}

/// Host 自主色彩变化（如系统开关 HDR 或拖动 SDR 内容亮度滑块）：
/// 仅在目标需要变更动态范围/白点时触发，并严格按连接门控推送 `VideoColorState`（绝不走全局广播）。
pub async fn notify_display_color_change(
    state: &Arc<Mutex<HostState>>,
    scope: ShareScope,
    display: TargetDisplayState,
) {
    let maybe_renegotiate = {
        let st = state.lock().await;
        let table = st.video_tx.targets.lock().unwrap();
        let Some(target) = table.values().find(|t| t.spec.scope == scope) else {
            return;
        };
        let capture_id = target.spec.id;
        let cfg_gen = target.current_config_gen();
        let cur_color = target.spec.profile.color_space;
        let subs: Vec<(u64, u64)> = target.lanes.iter().map(|(&s, l)| (s, l.epoch)).collect();
        let prior_spec = target.spec.clone();
        let prior_geom = target.geometry();
        drop(table);

        // 检查目标在线订阅共同能力是否要求在 SDR <-> HDR10 之间热切编码
        let mut common_caps = st.host_capabilities.clone();
        let mut common_minor = PROTOCOL_MINOR;
        let mut all_prefer_hdr = true;
        let mut all_prefer_444 = true;
        let mut min_fps = prior_spec.profile.max_fps;
        let mut common_preferred = None;
        let mut union_excluded = Vec::new();
        for &(sub_sid, sub_wire) in &subs {
            let Some(live) = st.active_sessions.get(&sub_sid) else {
                continue;
            };
            common_caps = intersect_caps(&common_caps, &live.video.capabilities);
            common_minor = common_minor.min(live.video.peer_minor);
            all_prefer_hdr &= live.video.prefs.prefer_hdr;
            all_prefer_444 &= live.video.prefs.prefer_444;
            min_fps = min_fps.min(live.video.prefs.max_fps);
            if live.video.preferred_codecs.get(&sub_wire).copied().flatten()
                == Some(VideoCodec::H264_8Bit)
            {
                common_preferred = Some(VideoCodec::H264_8Bit);
            }
            if let Some(ex) = live.video.excluded_codecs.get(&sub_wire) {
                for &c in ex {
                    if !union_excluded.contains(&c) {
                        union_excluded.push(c);
                    }
                }
            }
        }
        let common_prefs = StreamPreferences {
            max_fps: min_fps,
            max_bitrate_mbps: prior_spec.prefs.max_bitrate_mbps,
            show_remote_cursor: prior_spec.prefs.show_remote_cursor,
            prefer_444: all_prefer_444,
            prefer_hdr: all_prefer_hdr,
        };
        let desired = negotiate_video_profile_v2(
            &st.host_capabilities,
            &common_caps,
            &common_prefs,
            display.hdr_active,
            common_preferred,
            &union_excluded,
            common_minor,
        );
        match desired {
            Ok(mut next_profile)
                if next_profile.codec != prior_spec.profile.codec
                    || next_profile.color_space != cur_color =>
            {
                next_profile.max_fps = next_profile.max_fps.min(min_fps).max(1);
                if display.sdr_white_nits > 0 {
                    next_profile.sdr_white_nits = clamp_sdr_white_nits(display.sdr_white_nits);
                }
                next_profile.max_luminance_nits = display.max_luminance_nits;
                let mut next_spec = prior_spec.clone();
                next_spec.id = epoch();
                next_spec.profile = next_profile;
                Some((prior_spec, prior_geom, next_spec, st.hooks.clone()))
            }
            _ => {
                // 编码不变，仅更新色彩元数据（如 SDR 白点滑块调整）并定向推送
                st.send_gated_color_state_for_target(
                    capture_id,
                    cfg_gen,
                    cur_color,
                    display.max_luminance_nits,
                    display.sdr_white_nits,
                );
                None
            }
        }
    };

    let Some((prior_spec, prior_geom, next_spec, hooks)) = maybe_renegotiate else {
        return;
    };
    let Ok(mut staged) =
        Prepared::start(hooks.clone(), vec![next_spec.clone()], Duration::from_millis(2500)).await
    else {
        return;
    };
    let old_id = {
        let mut st = state.lock().await;
        let mut updated_lanes = Vec::new();
        let mut next_cfg_gen = 0u32;
        let res = staged.commit(|| {
            let mut table = st.video_tx.targets.lock().unwrap();
            let Some(existing) = table.get(&prior_spec.id) else {
                return Err(denied("色彩热切期间目标已结束"));
            };
            if existing.spec != prior_spec || existing.geometry() != prior_geom {
                return Err(denied("色彩热切期间目标已变更"));
            }
            let mut old = table.remove(&prior_spec.id).unwrap();
            let replacement = old.replace(Target::new(next_spec.clone(), hooks.as_ref()));
            next_cfg_gen = replacement.next_wire_config_gen_hint();
            for (&sub_sid, lane) in &replacement.lanes {
                updated_lanes.push((sub_sid, lane.epoch));
            }
            table.insert(next_spec.id, replacement);
            Ok(())
        });
        if res.is_err() {
            return;
        }
        for (sub_sid, sub_wire) in updated_lanes {
            if let Some(live) = st.active_sessions.get_mut(&sub_sid) {
                live.video.subscriptions.insert(sub_wire, next_spec.id);
            }
        }
        st.send_gated_color_state_for_target(
            next_spec.id,
            next_cfg_gen,
            next_spec.profile.color_space,
            next_spec.profile.max_luminance_nits,
            next_spec.profile.sdr_white_nits,
        );
        staged.committed = true;
        prior_spec.id
    };
    if let Some(h) = hooks {
        h.activate_capture(&next_spec);
        h.on_unsubscribe(old_id);
    }
}
