use super::tests::spawn_host;
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::Mutex as SyncMutex;
use tokio::time::timeout;

#[derive(Default)]
struct Hooks {
    active: SyncMutex<Vec<CaptureSpec>>,
    staged: SyncMutex<Vec<u64>>,
    reject_one: AtomicBool,
    reject_hevc: AtomicBool,
    delay: AtomicBool,
    reject_commit: AtomicBool,
    requests: AtomicUsize,
    released: SyncMutex<Vec<u32>>,
}

impl HostHooks for Hooks {
    fn verifies_video_profile(&self) -> bool {
        true
    }
    fn prepare_capture(&self, spec: &CaptureSpec) -> Result<()> {
        self.staged.lock().unwrap().push(spec.id);
        if self.delay.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2_750));
        }
        if self.reject_hevc.load(Ordering::SeqCst) && spec.profile.codec == VideoCodec::Hevc8BitMain
        {
            return Err(NnError::Transport("HEVC unavailable".into()));
        }
        if self.reject_one.load(Ordering::SeqCst) && spec.scope == screen(1) {
            return Err(NnError::Transport("test rejection".into()));
        }
        Ok(())
    }
    fn commit_prepared(
        &self,
        _specs: &[CaptureSpec],
        commit: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        if self.reject_commit.load(Ordering::SeqCst) {
            return Err(NnError::Transport("stale frame".into()));
        }
        commit()
    }
    fn cancel_prepared_capture(&self, id: u64) {
        self.staged.lock().unwrap().retain(|&s| s != id);
    }
    fn activate_capture(&self, spec: &CaptureSpec) {
        self.cancel_prepared_capture(spec.id);
        self.active.lock().unwrap().push(spec.clone());
    }
    fn on_unsubscribe(&self, id: u64) {
        self.active.lock().unwrap().retain(|s| s.id != id);
    }
    fn on_keyframe_requested(&self, _: u64, _: bool) {
        self.requests.fetch_add(1, Ordering::SeqCst);
    }
    fn on_release_keys(&self, keys: &[u32]) {
        self.released.lock().unwrap().extend_from_slice(keys);
    }
}
impl Hooks {
    fn id(&self, scope: ShareScope) -> u64 {
        self.active
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.scope == scope)
            .unwrap()
            .id
    }
}
fn screen(n: u32) -> ShareScope {
    ShareScope::Display { display_id: n }
}
fn idr(id: u64) -> Arc<EncodedAccessUnit> {
    Arc::new(EncodedAccessUnit {
        window_epoch: id,
        geometry_epoch: 1,
        codec_config_gen: 1,
        segment_id: 1,
        frame_seq: 1,
        pts_us: 5,
        codec: VideoCodec::H264_8Bit,
        kind: FrameKind::IdrWithConfig,
        coded_width: 64,
        coded_height: 64,
        visible_width: 64,
        visible_height: 64,
        payload: Bytes::from_static(b"picture"),
    })
}

async fn client(
    host: &NnEndpoint,
    state: &Arc<Mutex<HostState>>,
    identity: &DeviceIdentity,
    mask: PermissionMask,
) -> (NnEndpoint, ControllerSession) {
    let ep = NnEndpoint::bind(identity, NetworkPolicy::LoopbackOnly)
        .await
        .unwrap();
    let ticket = host.issue_ticket(60, mask).unwrap();
    state.lock().await.tickets.register(ticket.clone());
    let session = ControllerSession::connect_with_ticket(&ep, &ticket, "local test", mask)
        .await
        .unwrap();
    (ep, session)
}

async fn first(s: &ControllerSession) -> (RecvStream, EncodedAccessUnit) {
    timeout(Duration::from_secs(2), async {
        loop {
            let mut stream = s.conn.accept_uni().await.unwrap();
            match read_stream_kind(&mut stream).await.unwrap() {
                StreamKind::VideoSegment => {
                    let header = read_video_segment_header(&mut stream).await.unwrap();
                    let frame = read_video_frame(&mut stream, &header)
                        .await
                        .unwrap()
                        .unwrap();
                    return (stream, frame);
                }
                StreamKind::Control => {
                    let msg = read_control_msg(&mut stream).await.unwrap();
                    assert!(
                        matches!(msg, ControlMsg::HostPathFeedback { .. }),
                        "unexpected control stream before video segment: {msg:?}"
                    );
                }
                other => panic!("expected VideoSegment stream, got {other:?}"),
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn subscriptions_are_private_reference_counted_and_revoked_immediately() {
    let (host, state, task) = spawn_host(&DeviceIdentity::generate(), TrustStore::default()).await;
    let hooks = Arc::new(Hooks::default());
    state.lock().await.hooks = Some(hooks.clone());
    let pubsub = state.lock().await.video_sender();
    let (ep, mut ctrl) = client(
        &host,
        &state,
        &DeviceIdentity::generate(),
        PermissionMask::FULL_CONTROL,
    )
    .await;
    let (view_ep, mut view) = client(
        &host,
        &state,
        &DeviceIdentity::generate(),
        PermissionMask::READ_ONLY,
    )
    .await;
    ctrl.acquire_input_lease(4000).await.unwrap();
    let own = ctrl.subscribe_target(screen(0), None).await.unwrap();
    assert_eq!(ctrl.subscribe_target(screen(0), None).await.unwrap(), own);
    let other = view.subscribe_target(screen(1), None).await.unwrap();
    assert!(view
        .subscribe_target(ShareScope::SingleWindow { window_id: 7 }, None)
        .await
        .is_err());
    assert!(view
        .subscribe_target(ShareScope::AuthorizedApp { app_pid: 7 }, None)
        .await
        .is_err());
    let prefs = StreamPreferences {
        max_fps: 30,
        ..Default::default()
    };
    assert!(view.set_stream_preferences(prefs).await.is_err());
    assert_eq!(view.video_status(other.0).unwrap().1, 60);
    let id = hooks.id(screen(0));
    assert_ne!(id, own.0);
    assert_eq!(pubsub.send(idr(own.0)), 0);
    assert_eq!(pubsub.send(idr(id)), 1);
    let (_s1, a) = first(&ctrl).await;
    assert_eq!(a.window_epoch, own.0);
    assert!(timeout(Duration::from_millis(45), view.conn.accept_uni())
        .await
        .is_err());
    let shared = view.subscribe_target(screen(0), None).await.unwrap();
    assert_ne!(shared.0, own.0);
    assert_eq!(hooks.active.lock().unwrap().len(), 2);
    assert!(ctrl.set_stream_preferences(prefs).await.is_err());
    assert!(ctrl
        .send_input(
            ctrl.session_epoch,
            shared.0,
            1,
            1,
            InputAction::KeyDown { scancode: 1 }
        )
        .await
        .is_err());
    assert!(ctrl
        .send_input(
            ctrl.session_epoch,
            own.0,
            own.1,
            2,
            InputAction::KeyDown { scancode: 2 }
        )
        .await
        .is_ok());
    assert_eq!(pubsub.send(idr(id)), 2);
    let (_s2, b) = first(&view).await;
    assert_eq!(b.window_epoch, shared.0);
    let (_s3, c) = first(&ctrl).await;
    assert_eq!(c.window_epoch, own.0);
    view.unsubscribe_target(shared.0).await.unwrap();
    assert_eq!(hooks.id(screen(0)), id);
    let again = view.subscribe_target(screen(0), None).await.unwrap();
    assert_ne!(again.0, shared.0);
    assert!(state.lock().await.revoke_controller(&view_ep.id()));
    assert!(hooks.released.lock().unwrap().is_empty());
    assert_eq!(hooks.active.lock().unwrap().len(), 1);
    assert_eq!(pubsub.send(idr(id)), 1);
    ctrl.unsubscribe_target(own.0).await.unwrap();
    assert_eq!(pubsub.send(idr(id)), 0);
    assert!(hooks.active.lock().unwrap().is_empty());
    assert!(state.lock().await.revoke_controller(&ep.id()));
    timeout(Duration::from_secs(2), async {
        while !state.lock().await.active_sessions.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(*hooks.released.lock().unwrap(), vec![2]);
    drop((ctrl, view));
    task.abort();
    ep.close().await;
    view_ep.close().await;
    host.close().await;
}

#[tokio::test]
async fn prepare_failure_rolls_back_every_window_and_keeps_wire_clock_monotonic() {
    let (host, state, task) = spawn_host(&DeviceIdentity::generate(), TrustStore::default()).await;
    let hooks = Arc::new(Hooks::default());
    state.lock().await.hooks = Some(hooks.clone());
    let pubsub = state.lock().await.video_sender();
    let (ep, mut ctrl) = client(
        &host,
        &state,
        &DeviceIdentity::generate(),
        PermissionMask::FULL_CONTROL,
    )
    .await;
    let prefs = StreamPreferences {
        max_fps: 30,
        ..Default::default()
    };
    assert!(ctrl.verifies_video_profile);
    assert!(ctrl.set_stream_preferences(prefs).await.is_err());
    ctrl.acquire_input_lease(5000).await.unwrap();
    let a = ctrl.subscribe_target(screen(0), None).await.unwrap();
    let b = ctrl.subscribe_target(screen(1), None).await.unwrap();
    let old = hooks.active.lock().unwrap().clone();
    let one = hooks.id(screen(0));
    assert_eq!(pubsub.send(idr(one)), 1);
    let (_s1, prior) = first(&ctrl).await;
    hooks.reject_one.store(true, Ordering::SeqCst);
    assert!(ctrl.set_stream_preferences(prefs).await.is_err());
    assert_eq!(*hooks.active.lock().unwrap(), old);
    assert!(hooks.staged.lock().unwrap().is_empty());
    assert_eq!(ctrl.video_status(a.0).unwrap().1, 60);
    hooks.reject_one.store(false, Ordering::SeqCst);
    hooks.reject_commit.store(true, Ordering::SeqCst);
    assert!(ctrl.set_stream_preferences(prefs).await.is_err());
    assert_eq!(*hooks.active.lock().unwrap(), old);
    assert!(hooks.staged.lock().unwrap().is_empty());
    hooks.reject_commit.store(false, Ordering::SeqCst);
    assert_eq!(ctrl.set_stream_preferences(prefs).await.unwrap(), prefs);
    for w in [a.0, b.0] {
        assert_eq!(ctrl.video_status(w).unwrap().1, 30);
    }
    assert_eq!(pubsub.send(idr(one)), 0);
    let mut changed = idr(hooks.id(screen(0)));
    Arc::make_mut(&mut changed).visible_width = 60;
    assert_eq!(pubsub.send(changed), 1);
    let (_s2, new) = first(&ctrl).await;
    assert_eq!(new.window_epoch, prior.window_epoch);
    assert!(new.geometry_epoch > prior.geometry_epoch);
    assert!(new.segment_id > prior.segment_id && new.frame_seq > prior.frame_seq);
    assert!(new.codec_config_gen > prior.codec_config_gen && new.pts_us > prior.pts_us);
    assert_eq!(
        ctrl.set_stream_preferences(StreamPreferences {
            max_fps: 120,
            ..prefs
        })
        .await
        .unwrap()
        .max_fps,
        60
    );
    drop(ctrl);
    task.abort();
    ep.close().await;
    host.close().await;
}


#[tokio::test]
async fn stopped_static_stream_triggers_one_cooled_request_without_next_picture() {
    let (host, state, task) = spawn_host(&DeviceIdentity::generate(), TrustStore::default()).await;
    let hooks = Arc::new(Hooks::default());
    state.lock().await.hooks = Some(hooks.clone());
    let pubsub = state.lock().await.video_sender();
    let (ep, mut ctrl) = client(
        &host,
        &state,
        &DeviceIdentity::generate(),
        PermissionMask::READ_ONLY,
    )
    .await;
    let (wire, _, _) = ctrl.subscribe_target(screen(0), None).await.unwrap();
    timeout(Duration::from_secs(2), async {
        while hooks.requests.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let id = hooks.id(screen(0));
    assert_eq!(pubsub.send(idr(id)), 1);
    let (mut stream, a) = first(&ctrl).await;
    assert_eq!(a.window_epoch, wire);
    stream.stop(VIDEO_RESET_STALE_SEGMENT.into()).unwrap();
    timeout(Duration::from_millis(820), async {
        while hooks.requests.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("no more captured pixels arrived");
    for _ in 0..8 {
        ctrl.request_keyframe(wire, false).await.unwrap();
    }
    assert_eq!(pubsub.send(idr(id)), 1);
    let (_s, b) = first(&ctrl).await;
    assert!(b.segment_id > a.segment_id);
    assert_eq!(hooks.requests.load(Ordering::SeqCst), 2);
    drop(ctrl);
    task.abort();
    ep.close().await;
    host.close().await;
}


#[tokio::test]
async fn timeout_cancels_the_shadow_immediately_and_preserves_the_old_route() {
    let (host, state, task) = spawn_host(&DeviceIdentity::generate(), TrustStore::default()).await;
    let hooks = Arc::new(Hooks::default());
    state.lock().await.hooks = Some(hooks.clone());
    let publisher = state.lock().await.video_sender();
    let (ep, mut ctrl) = client(
        &host,
        &state,
        &DeviceIdentity::generate(),
        PermissionMask::FULL_CONTROL,
    )
    .await;
    ctrl.acquire_input_lease(4000).await.unwrap();
    let (wire, _, _) = ctrl.subscribe_target(screen(0), None).await.unwrap();
    let old = hooks.id(screen(0));
    hooks.delay.store(true, Ordering::SeqCst);
    let prefs = StreamPreferences {
        max_fps: 30,
        ..Default::default()
    };
    let begin = Instant::now();
    assert!(ctrl.set_stream_preferences(prefs).await.is_err());
    assert!(
        begin.elapsed() < Duration::from_millis(2_720),
        "waited for the late driver"
    );
    assert!(hooks.staged.lock().unwrap().is_empty());
    assert_eq!(hooks.id(screen(0)), old);
    assert_eq!(ctrl.video_status(wire).unwrap().1, 60);
    assert_eq!(publisher.send(idr(old)), 1);
    let (_s, au) = first(&ctrl).await;
    assert_eq!(au.window_epoch, wire);
    tokio::time::sleep(Duration::from_millis(310)).await;
    assert!(hooks.staged.lock().unwrap().is_empty());
    assert_eq!(hooks.id(screen(0)), old);
    drop(ctrl);
    task.abort();
    ep.close().await;
    host.close().await;
}


#[tokio::test]
async fn hevc_rejection_falls_back_to_a_new_verified_h264_capture() {
    let (host, state, task) = spawn_host(&DeviceIdentity::generate(), TrustStore::default()).await;
    let hooks = Arc::new(Hooks::default());
    hooks.reject_hevc.store(true, Ordering::SeqCst);
    let caps = CodecCapabilities {
        hevc_8bit_main: true,
        max_fps: 60,
        ..Default::default()
    };
    {
        let mut st = state.lock().await;
        st.host_capabilities = caps.clone();
        st.hooks = Some(hooks.clone());
    }
    let ep = NnEndpoint::bind(&DeviceIdentity::generate(), NetworkPolicy::LoopbackOnly)
        .await
        .unwrap()
        .with_decoder(CodecCapabilities {
            max_fps: 30,
            ..caps
        });
    let ticket = host.issue_ticket(60, PermissionMask::READ_ONLY).unwrap();
    state.lock().await.tickets.register(ticket.clone());
    let mut ctrl = ControllerSession::connect_with_ticket(
        &ep,
        &ticket,
        "codec test",
        PermissionMask::READ_ONLY,
    )
    .await
    .unwrap();
    let (wire, _, profile) = ctrl
        .subscribe_target(screen(0), Some(VideoCodec::Hevc8BitMain))
        .await
        .unwrap();
    assert_eq!(profile.codec, VideoCodec::H264_8Bit);
    assert_eq!(ctrl.video_status(wire).unwrap().1, 30);
    assert!(hooks.staged.lock().unwrap().is_empty());
    assert_eq!(hooks.active.lock().unwrap().len(), 1);
    drop(ctrl);
    task.abort();
    ep.close().await;
    host.close().await;
}


#[tokio::test]
async fn window_catalog_blocks_stale_frames_until_the_same_window_has_a_fresh_idr() {
    let (host, state, task) = spawn_host(&DeviceIdentity::generate(), TrustStore::default()).await;
    let hooks = Arc::new(Hooks::default());
    let mut window = WindowNode {
        window_id: 7,
        window_epoch: 42,
        app_pid: 13,
        title: String::new(),
        logical_rect: crate::LogicalRect {
            x: 0,
            y: 0,
            width: 64,
            height: 64,
        },
        backing_scale: 1.0,
        minimized: false,
        protected_content: false,
        owner_window_id: None,
        modal_blocked_by: None,
    };
    let update = |w: WindowNode| async {
        state.lock().await.update_windows(vec![w]);
    };
    state.lock().await.hooks = Some(hooks.clone());
    update(window.clone()).await;
    let video = state.lock().await.video_sender();
    let (ep, mut ctrl) = client(
        &host,
        &state,
        &DeviceIdentity::generate(),
        PermissionMask::READ_ONLY,
    )
    .await;
    let scope = ShareScope::SingleWindow { window_id: 7 };
    let (wire, _, _) = ctrl.subscribe_target(scope, None).await.unwrap();
    let id = hooks.id(scope);
    assert_eq!(video.send(idr(id)), 1);
    let (_, first_frame) = first(&ctrl).await;
    assert_eq!(first_frame.window_epoch, wire);
    window.protected_content = true;
    update(window.clone()).await;
    assert_eq!(video.send(idr(id)), 0);
    window.protected_content = false;
    window.minimized = true;
    update(window.clone()).await;
    assert_eq!(video.send(idr(id)), 0);
    window.minimized = false;
    update(window.clone()).await;
    let mut delta = idr(id);
    Arc::make_mut(&mut delta).kind = FrameKind::Predicted;
    assert_eq!(video.send(delta), 0);
    let mut key = idr(id);
    Arc::make_mut(&mut key).segment_id = 2;
    assert_eq!(video.send(key), 1);
    let (_, resumed) = first(&ctrl).await;
    assert!(resumed.segment_id > first_frame.segment_id);
    assert_eq!(resumed.window_epoch, wire);
    state.lock().await.update_windows(Vec::new());
    assert_eq!(video.send(idr(id)), 0);
    window.app_pid += 1;
    update(window.clone()).await;
    assert_eq!(video.send(idr(id)), 0);
    window.app_pid -= 1;
    window.window_epoch += 1;
    update(window).await;
    assert_eq!(video.send(idr(id)), 0);
    ctrl.unsubscribe_target(wire).await.unwrap();
    assert!(hooks.active.lock().unwrap().is_empty());
    drop(ctrl);
    task.abort();
    ep.close().await;
    host.close().await;
}


#[tokio::test]
async fn last_partial_write_times_out_without_another_frame_or_stalling_a_sibling() {
    let (host, state, task) = spawn_host(&DeviceIdentity::generate(), TrustStore::default()).await;
    let hooks = Arc::new(Hooks::default());
    state.lock().await.hooks = Some(hooks.clone());
    let video = state.lock().await.video_sender();
    let (ep, mut ctrl) = client(
        &host,
        &state,
        &DeviceIdentity::generate(),
        PermissionMask::READ_ONLY,
    )
    .await;
    let (wire, _, _) = ctrl.subscribe_target(screen(0), None).await.unwrap();
    let (sibling, _, _) = ctrl.subscribe_target(screen(1), None).await.unwrap();
    timeout(Duration::from_secs(2), async {
        while hooks.requests.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let target = hooks.id(screen(0));
    assert_eq!(video.send(idr(target)), 1);
    let (mut stalled, a) = first(&ctrl).await;
    assert_eq!(a.window_epoch, wire);

    // Keep the stream open without reading. Stream receive window is now 16 MiB, so
    // publishing 3 × 8 MiB frames saturates the per-stream flow-control window and forces
    // a partial write beyond flow control that must time out and request a fresh segment.
    for _ in 0..3 {
        let mut last = idr(target);
        let delta = Arc::make_mut(&mut last);
        delta.kind = FrameKind::Predicted;
        delta.payload = Bytes::from(vec![0; crate::proto::MAX_VIDEO_FRAME_BYTES]);
        let _ = video.send(last);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(video.send(idr(hooks.id(screen(1)))), 1);
    let (_healthy, b) = first(&ctrl).await;
    assert_eq!(b.window_epoch, sibling);
    timeout(Duration::from_secs(2), async {
        while hooks.requests.load(Ordering::SeqCst) < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the timed-out writer must request a new segment");
    let mut after_loss = idr(target);
    Arc::make_mut(&mut after_loss).kind = FrameKind::Predicted;
    assert_eq!(video.send(after_loss), 0);
    let reset = timeout(
        Duration::from_secs(2),
        stalled.read_to_end(crate::proto::MAX_VIDEO_FRAME_BYTES + 256),
    )
    .await
    .unwrap();
    assert!(
        reset.is_err(),
        "a partial picture must be reset, never finished"
    );
    assert_eq!(video.send(idr(target)), 1);
    let (_resumed, c) = first(&ctrl).await;
    assert_eq!(c.window_epoch, wire);
    assert!(c.segment_id > a.segment_id);
    drop(ctrl);
    task.abort();
    ep.close().await;
    host.close().await;
}

#[tokio::test]
async fn rd054_hot_switch_releases_pressed_keys_and_mouse_buttons_before_switching() {
    #[derive(Default)]
    struct InputHooks {
        base: Hooks,
        mouse_ups: SyncMutex<Vec<(u64, u8)>>,
    }
    impl HostHooks for InputHooks {
        fn verifies_video_profile(&self) -> bool {
            true
        }
        fn prepare_capture(&self, spec: &CaptureSpec) -> Result<()> {
            self.base.prepare_capture(spec)
        }
        fn cancel_prepared_capture(&self, id: u64) {
            self.base.cancel_prepared_capture(id);
        }
        fn activate_capture(&self, spec: &CaptureSpec) {
            self.base.activate_capture(spec);
        }
        fn on_unsubscribe(&self, id: u64) {
            self.base.on_unsubscribe(id);
        }
        fn on_release_keys(&self, keys: &[u32]) {
            self.base.on_release_keys(keys);
        }
        fn on_input(&self, window_epoch: u64, _geometry_epoch: u64, action: &InputAction) {
            if let InputAction::MouseUp { button, .. } = action {
                self.mouse_ups.lock().unwrap().push((window_epoch, *button));
            }
        }
    }

    let (host, state, task) = spawn_host(&DeviceIdentity::generate(), TrustStore::default()).await;
    let hooks = Arc::new(InputHooks::default());
    state.lock().await.hooks = Some(hooks.clone());
    let (ep, mut ctrl) = client(
        &host,
        &state,
        &DeviceIdentity::generate(),
        PermissionMask::FULL_CONTROL,
    )
    .await;
    ctrl.acquire_input_lease(5000).await.unwrap();
    let (wire, geom, _) = ctrl.subscribe_target(screen(0), None).await.unwrap();
    // 按住键盘键与鼠标左键不放
    ctrl.send_input(
        ctrl.session_epoch,
        wire,
        geom,
        1,
        InputAction::KeyDown { scancode: 0x04 },
    )
    .await
    .unwrap();
    ctrl.send_input(
        ctrl.session_epoch,
        wire,
        geom,
        2,
        InputAction::MouseDown {
            button: 1,
            norm_x: 0.4,
            norm_y: 0.5,
        },
    )
    .await
    .unwrap();
    assert!(hooks.base.released.lock().unwrap().is_empty());
    assert!(hooks.mouse_ups.lock().unwrap().is_empty());

    // 发起热切偏好 -> 进入 switching 前必须立即释放已按下的键盘扫描码和鼠标左键
    ctrl.set_stream_preferences(StreamPreferences {
        max_fps: 30,
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(*hooks.base.released.lock().unwrap(), vec![0x04]);
    assert_eq!(hooks.mouse_ups.lock().unwrap().len(), 1);
    assert_eq!(hooks.mouse_ups.lock().unwrap()[0].1, 1);

    drop(ctrl);
    task.abort();
    ep.close().await;
    host.close().await;
}

#[tokio::test]
async fn rd056_decode_failure_report_downgrades_hevc_to_h264_for_readonly_and_ignores_stale_gen() {
    let (host, state, task) = spawn_host(&DeviceIdentity::generate(), TrustStore::default()).await;
    let hooks = Arc::new(Hooks::default());
    let caps = CodecCapabilities {
        h264_8bit: true,
        hevc_8bit_main: true,
        max_fps: 144,
        max_bitrate_mbps: 500,
        ..Default::default()
    };
    {
        let mut st = state.lock().await;
        st.host_capabilities = caps.clone();
        st.hooks = Some(hooks.clone());
    }
    let ep = NnEndpoint::bind(&DeviceIdentity::generate(), NetworkPolicy::LoopbackOnly)
        .await
        .unwrap()
        .with_decoder(caps);
    let ticket = host.issue_ticket(60, PermissionMask::READ_ONLY).unwrap();
    state.lock().await.tickets.register(ticket.clone());
    let mut ctrl = ControllerSession::connect_with_ticket(
        &ep,
        &ticket,
        "readonly-rd056",
        PermissionMask::READ_ONLY,
    )
    .await
    .unwrap();
    assert_eq!(ctrl.peer_minor, crate::proto::PROTOCOL_MINOR);
    let (wire, _, profile) = ctrl.subscribe_target(screen(0), None).await.unwrap();
    assert_eq!(profile.codec, VideoCodec::Hevc8BitMain);
    let pubsub = state.lock().await.video_sender();
    let old_id = hooks.id(screen(0));
    // 发布 1 帧 HEVC IDR 使线配置代推进到 1
    let mut hevc_idr = idr(old_id);
    Arc::make_mut(&mut hevc_idr).codec = VideoCodec::Hevc8BitMain;
    assert_eq!(pubsub.send(hevc_idr), 1);
    let (_s1, first_au) = first(&ctrl).await;
    assert_eq!(first_au.codec, VideoCodec::Hevc8BitMain);
    assert_eq!(first_au.codec_config_gen, 1);

    // 迟到的旧代 (gen=99 不匹配当前代 1) 上报必须被去重忽略，不触发切换
    ctrl.report_decode_failure(wire, 99, VideoCodec::Hevc8BitMain)
        .await
        .unwrap();
    ctrl.ping(1).await.unwrap();
    assert_eq!(hooks.id(screen(0)), old_id);

    // 只读会话按 VIEW 权限上报当前代 (gen=1) Hevc8BitMain 连续硬解失败 -> Host 自主热切至 H264_8Bit
    ctrl.report_decode_failure(wire, 1, VideoCodec::Hevc8BitMain)
        .await
        .unwrap();
    ctrl.ping(2).await.unwrap();
    let new_id = hooks.id(screen(0));
    assert_ne!(new_id, old_id);
    let new_spec = hooks
        .active
        .lock()
        .unwrap()
        .iter()
        .find(|s| s.id == new_id)
        .unwrap()
        .clone();
    assert_eq!(new_spec.profile.codec, VideoCodec::H264_8Bit);

    // 再次从新目标发布 H.264 IDR，验证 codec_config_gen 严格递增且控制端能无缝接收；
    // 同时验证 peer_minor >= 2 的活跃 VIEW 订阅收到了门控的 VideoColorState 单向控制推送。
    assert_eq!(pubsub.send(idr(new_id)), 1);
    let mut got_color_state = false;
    let second_au = timeout(Duration::from_secs(2), async {
        loop {
            let mut stream = ctrl.conn.accept_uni().await.unwrap();
            match read_stream_kind(&mut stream).await.unwrap() {
                StreamKind::Control => {
                    let msg = read_control_msg(&mut stream).await.unwrap();
                    match msg {
                        ControlMsg::VideoColorState {
                            window_epoch,
                            codec_config_gen,
                            color_space,
                            ..
                        } => {
                            assert_eq!(window_epoch, wire);
                            assert!(codec_config_gen > first_au.codec_config_gen);
                            assert_eq!(color_space, VideoColorSpace::SdrBt709);
                            got_color_state = true;
                        }
                        ControlMsg::HostPathFeedback { .. } => {}
                        other => panic!("unexpected control push: {other:?}"),
                    }
                }
                StreamKind::VideoSegment => {
                    let header = read_video_segment_header(&mut stream).await.unwrap();
                    let frame = read_video_frame(&mut stream, &header)
                        .await
                        .unwrap()
                        .unwrap();
                    break frame;
                }
                other => panic!("unexpected stream kind: {other:?}"),
            }
        }
    })
    .await
    .unwrap();
    assert!(got_color_state, "peer_minor>=2 应收到定向 VideoColorState");
    assert_eq!(second_au.codec, VideoCodec::H264_8Bit);
    assert!(second_au.codec_config_gen > first_au.codec_config_gen);

    drop(ctrl);
    task.abort();
    ep.close().await;
    host.close().await;
}

#[tokio::test]
async fn rd023_heterogeneous_two_window_budgets_cap_each_window_without_overfunding_sdr() {
    let (host, state, task) = spawn_host(&DeviceIdentity::generate(), TrustStore::default()).await;
    let hooks = Arc::new(Hooks::default());
    let caps = CodecCapabilities {
        h264_8bit: true,
        hevc_8bit_main: true,
        hevc_10bit_main10: true,
        hdr10_pq: true,
        max_fps: 144,
        max_bitrate_mbps: 500,
        ..Default::default()
    };
    {
        let mut st = state.lock().await;
        st.host_capabilities = caps.clone();
        st.hooks = Some(hooks.clone());
    }
    let ep = NnEndpoint::bind(&DeviceIdentity::generate(), NetworkPolicy::LoopbackOnly)
        .await
        .unwrap()
        .with_decoder(caps);
    let ticket = host.issue_ticket(60, PermissionMask::FULL_CONTROL).unwrap();
    state.lock().await.tickets.register(ticket.clone());
    let mut ctrl = ControllerSession::connect_with_ticket(
        &ep,
        &ticket,
        "rd023-test",
        PermissionMask::FULL_CONTROL,
    )
    .await
    .unwrap();
    let (_w0, _, _) = ctrl.subscribe_target(screen(0), None).await.unwrap();
    let (_w1, _, _) = ctrl.subscribe_target(screen(1), None).await.unwrap();
    let id0 = hooks.id(screen(0));
    let id1 = hooks.id(screen(1));
    // 人为把 screen(1) 的 profile 标为 4K60 HDR (win_cap = 50M)，screen(0) 为 4K60 SDR (win_cap = 25M)
    let (sid, budgets, auto_ceiling) = {
        let st = state.lock().await;
        {
            let mut table = st.video_tx.targets.lock().unwrap();
            table.get_mut(&id1).unwrap().spec.profile.color_space = VideoColorSpace::Hdr10PqBt2020;
            table.get_mut(&id1).unwrap().spec.profile.codec = VideoCodec::Hevc10BitMain10;
        }
        let sid = *st.active_sessions.keys().next().unwrap();
        let (_, ceiling) = st.connection_bitrate_limits(sid, false).unwrap();
        let b = st.budgets(sid, 75_000_000, false, 0);
        (sid, b, ceiling)
    };
    let _ = sid;
    // 连接自动上限 = 25M + 50M = 75M
    assert_eq!(auto_ceiling, 75_000_000);
    let b0 = budgets.iter().find(|&&(id, _)| id == id0).unwrap().1;
    let b1 = budgets.iter().find(|&&(id, _)| id == id1).unwrap().1;
    // SDR 窗严格封顶 25M（绝不均分成 37.5M），HDR 窗得 50M
    assert_eq!(b0, 25_000_000);
    assert_eq!(b1, 50_000_000);

    // 验证中继 12M + FEC 20% 时按总暴露流量预留不超 12M
    let relay_budgets = {
        let st = state.lock().await;
        let sid = *st.active_sessions.keys().next().unwrap();
        st.budgets(sid, 12_000_000, true, 20)
    };
    let relay_sum: u32 = relay_budgets.iter().map(|&(_, r)| r).sum();
    assert!(
        relay_sum <= 6_000_000,
        "relay+FEC净视频总预算应预留冗余，实际={relay_sum}"
    );

    drop(ctrl);
    task.abort();
    ep.close().await;
    host.close().await;
}
