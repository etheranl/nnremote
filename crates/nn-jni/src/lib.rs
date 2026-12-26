//! `nn-jni`: Android 原生 Rust JNI 桥接层（直连 `nn-core`，同时支持 Android 控制端与被控端）：
//! - 所有 JNI 导出函数均用 `catch_unwind` 隔离，防止 Rust panic 击穿 JVM；
//! - 异步视频帧、剪贴板与光标回调通过 `JavaVM::attach_current_thread()` 安全投递到 Kotlin 层；
//! - 内置 Android `KeyEvent.KEYCODE_*` -> 规范 USB HID 映射，实现 Android ↔ macOS / Windows 键盘互通。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use iroh::{EndpointAddr, EndpointId};
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jbyte, jfloat, jint, jlong, jlongArray, jstring, JNI_FALSE, JNI_TRUE};
use jni::{JNIEnv, JavaVM};
use nn_core::media::{
    read_video_frame, read_video_segment_header, EncodedAccessUnit, FrameKind,
    NegotiatedVideoProfile, VideoCodec, VideoReceiverHub,
};
use nn_core::proto::{
    read_control_msg, read_stream_kind, CodecCapabilities, ControlMsg, InputAction, StreamKind,
};
use nn_core::{
    handle_host_connection, keymap, run_fec_datagram_receiver, ControllerSession, DeviceIdentity,
    FastInputSender, HostHooks, HostState, NetworkPolicy, NnEndpoint, PairingTicket,
    PermissionMask, ShareScope, SystemCursorShape, TrustStore,
};
use tokio::runtime::Runtime;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

struct JniRuntime {
    rt: Arc<Runtime>,
}

struct JniController {
    rt: Arc<Runtime>,
    endpoint: Option<NnEndpoint>,
    session: Arc<Mutex<ControllerSession>>,
    fast_input: FastInputSender,
    rx_task: JoinHandle<()>,
}

struct JniHost {
    rt: Arc<Runtime>,
    endpoint: Option<NnEndpoint>,
    endpoint_id: String,
    state: Arc<Mutex<HostState>>,
    video_tx: tokio::sync::broadcast::Sender<Arc<EncodedAccessUnit>>,
    accept_task: JoinHandle<()>,
    segment_seq: AtomicU64,
    frame_seq: AtomicU64,
}

fn jni_guard<T, F: FnOnce() -> T>(fallback: T, f: F) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

fn get_string(env: &mut JNIEnv, s: &JString) -> Option<String> {
    if s.is_null() {
        return None;
    }
    env.get_string(s).ok().map(|js| js.into())
}

fn new_jstring(env: &mut JNIEnv, s: &str) -> jstring {
    env.new_string(s)
        .map(|js| js.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

fn parse_policy(code: jint, relay_url: Option<String>) -> NetworkPolicy {
    match code {
        1 => NetworkPolicy::TailnetOnly,
        3 => {
            let relays = relay_url
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .into_iter()
                .collect();
            NetworkPolicy::AllowSelfHostedWan { relay_urls: relays }
        }
        4 => NetworkPolicy::LoopbackOnly,
        5 => NetworkPolicy::PublicP2P,
        _ => NetworkPolicy::LanAndTailnet,
    }
}

struct JniHostHooks {
    vm: JavaVM,
    callback: GlobalRef,
}

impl HostHooks for JniHostHooks {
    fn on_subscribe(
        &self,
        window_epoch: u64,
        _scope: ShareScope,
        profile: &NegotiatedVideoProfile,
    ) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let _ = env.call_method(
                self.callback.as_obj(),
                "onSubscribe",
                "(JI)V",
                &[
                    JValue::Long(window_epoch as jlong),
                    JValue::Int(profile.codec as jint),
                ],
            );
        }
    }

    fn on_unsubscribe(&self, window_epoch: u64) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let _ = env.call_method(
                self.callback.as_obj(),
                "onUnsubscribe",
                "(J)V",
                &[JValue::Long(window_epoch as jlong)],
            );
        }
    }

    fn on_keyframe_requested(&self, window_epoch: u64, _due_to_congestion: bool) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let _ = env.call_method(
                self.callback.as_obj(),
                "onKeyFrameRequested",
                "(J)V",
                &[JValue::Long(window_epoch as jlong)],
            );
        }
    }

    fn on_input(&self, _window_epoch: u64, _geometry_epoch: u64, action: &InputAction) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let (kind, btn, scancode, nx, ny, dx, dy, text_opt): (
                i32,
                i32,
                i32,
                f32,
                f32,
                f32,
                f32,
                Option<&str>,
            ) = match action {
                InputAction::KeyDown { scancode } => (1, 0, *scancode as i32, 0.0, 0.0, 0.0, 0.0, None),
                InputAction::KeyUp { scancode } => (2, 0, *scancode as i32, 0.0, 0.0, 0.0, 0.0, None),
                InputAction::MouseMove { norm_x, norm_y } => (3, 0, 0, *norm_x, *norm_y, 0.0, 0.0, None),
                InputAction::MouseDown { button, norm_x, norm_y } => {
                    (4, *button as i32, 0, *norm_x, *norm_y, 0.0, 0.0, None)
                }
                InputAction::MouseUp { button, norm_x, norm_y } => {
                    (5, *button as i32, 0, *norm_x, *norm_y, 0.0, 0.0, None)
                }
                InputAction::MouseClick { button, norm_x, norm_y } => {
                    (6, *button as i32, 0, *norm_x, *norm_y, 0.0, 0.0, None)
                }
                InputAction::Scroll { delta_x, delta_y, norm_x, norm_y } => {
                    (7, 0, 0, *norm_x, *norm_y, *delta_x, *delta_y, None)
                }
                InputAction::ImeCommit { utf8 } => (8, 0, 0, 0.0, 0.0, 0.0, 0.0, Some(utf8.as_str())),
            };
            let jtxt = match text_opt {
                Some(t) => env.new_string(t).ok().map(JObject::from).unwrap_or(JObject::null()),
                None => JObject::null(),
            };
            let _ = env.call_method(
                self.callback.as_obj(),
                "onRemoteInput",
                "(IIIFFFFLjava/lang/String;)V",
                &[
                    JValue::Int(kind),
                    JValue::Int(btn),
                    JValue::Int(scancode),
                    JValue::Float(nx),
                    JValue::Float(ny),
                    JValue::Float(dx),
                    JValue::Float(dy),
                    JValue::Object(&jtxt),
                ],
            );
        }
    }

    fn on_clipboard_text(&self, text_utf8: &str) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            if let Ok(jtxt) = env.new_string(text_utf8) {
                let obj = JObject::from(jtxt);
                let _ = env.call_method(
                    self.callback.as_obj(),
                    "onClipboardText",
                    "(Ljava/lang/String;)V",
                    &[JValue::Object(&obj)],
                );
            }
        }
    }

    fn on_bitrate_target(&self, bitrate_bps: u32, fec_redundancy_pct: u8) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let _ = env.call_method(
                self.callback.as_obj(),
                "onBitrateTarget",
                "(II)V",
                &[
                    JValue::Int(bitrate_bps as jint),
                    JValue::Int(fec_redundancy_pct as jint),
                ],
            );
        }
    }
}

fn spawn_controller_rx_task(
    rt: &Arc<Runtime>,
    conn: iroh::endpoint::Connection,
    vm: JavaVM,
    callback: GlobalRef,
) -> JoinHandle<()> {
    rt.spawn(async move {
        let hub = Arc::new(Mutex::new(VideoReceiverHub::default()));
        let vm = Arc::new(vm);
        let cb = Arc::new(callback);
        let conn_uni = conn.clone();
        let hub_uni = Arc::clone(&hub);
        let vm_uni = Arc::clone(&vm);
        let cb_uni = Arc::clone(&cb);
        let uni_loop = async move {
            while let Ok(mut uni) = conn_uni.accept_uni().await {
                let h = Arc::clone(&hub_uni);
                let vm_c = Arc::clone(&vm_uni);
                let cb_c = Arc::clone(&cb_uni);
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
                                    if let Ok(mut env) = vm_c.attach_current_thread() {
                                        if let Ok(jbytes) = env.byte_array_from_slice(&au.payload) {
                                            let obj = JObject::from(jbytes);
                                            let _ = env.call_method(
                                                cb_c.as_obj(),
                                                "onVideoFrame",
                                                "(JJIZIIII[B)V",
                                                &[
                                                    JValue::Long(au.window_epoch as jlong),
                                                    JValue::Long(au.pts_us as jlong),
                                                    JValue::Int(au.codec as jint),
                                                    JValue::Bool(if au.kind == FrameKind::IdrWithConfig {
                                                        JNI_TRUE
                                                    } else {
                                                        JNI_FALSE
                                                    }),
                                                    JValue::Int(au.coded_width as jint),
                                                    JValue::Int(au.coded_height as jint),
                                                    JValue::Int(au.visible_width as jint),
                                                    JValue::Int(au.visible_height as jint),
                                                    JValue::Object(&obj),
                                                ],
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        StreamKind::Control => {
                            while let Ok(msg) = read_control_msg(&mut uni).await {
                                match msg {
                                    ControlMsg::ClipboardInline { text_utf8, .. } => {
                                        if let Ok(mut env) = vm_c.attach_current_thread() {
                                            if let Ok(js) = env.new_string(&text_utf8) {
                                                let obj = JObject::from(js);
                                                let _ = env.call_method(
                                                    cb_c.as_obj(),
                                                    "onClipboardText",
                                                    "(Ljava/lang/String;)V",
                                                    &[JValue::Object(&obj)],
                                                );
                                            }
                                        }
                                    }
                                    ControlMsg::CursorShape(upd) => {
                                        if let Ok(mut env) = vm_c.attach_current_thread() {
                                            let code: i32 = match upd.shape {
                                                SystemCursorShape::IBeam => 2,
                                                SystemCursorShape::Pointer => 3,
                                                SystemCursorShape::ResizeEW => 4,
                                                SystemCursorShape::ResizeNS => 5,
                                                SystemCursorShape::Crosshair => 6,
                                                _ => 1,
                                            };
                                            let _ = env.call_method(
                                                cb_c.as_obj(),
                                                "onCursorShape",
                                                "(IZZ)V",
                                                &[
                                                    JValue::Int(code),
                                                    JValue::Bool(if upd.visible { JNI_TRUE } else { JNI_FALSE }),
                                                    JValue::Bool(if upd.captured_in_video {
                                                        JNI_TRUE
                                                    } else {
                                                        JNI_FALSE
                                                    }),
                                                ],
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

        let fec_loop = run_fec_datagram_receiver(conn, hub, move |au| {
            if let Ok(mut env) = vm.attach_current_thread() {
                if let Ok(jbytes) = env.byte_array_from_slice(&au.payload) {
                    let obj = JObject::from(jbytes);
                    let _ = env.call_method(
                        cb.as_obj(),
                        "onVideoFrame",
                        "(JJIZIIII[B)V",
                        &[
                            JValue::Long(au.window_epoch as jlong),
                            JValue::Long(au.pts_us as jlong),
                            JValue::Int(au.codec as jint),
                            JValue::Bool(if au.kind == FrameKind::IdrWithConfig {
                                JNI_TRUE
                            } else {
                                JNI_FALSE
                            }),
                            JValue::Int(au.coded_width as jint),
                            JValue::Int(au.coded_height as jint),
                            JValue::Int(au.visible_width as jint),
                            JValue::Int(au.visible_height as jint),
                            JValue::Object(&obj),
                        ],
                    );
                }
            }
        });

        tokio::select! {
            _ = uni_loop => {}
            _ = fec_loop => {}
        }
    })
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeCreateRuntime(
    _env: JNIEnv,
    _cls: JClass,
) -> jlong {
    jni_guard(0, || {
        let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("nn-jni-rt")
            .build()
        else {
            return 0;
        };
        Box::into_raw(Box::new(JniRuntime { rt: Arc::new(rt) })) as jlong
    })
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeDestroyRuntime(
    _env: JNIEnv,
    _cls: JClass,
    rt_ptr: jlong,
) {
    jni_guard((), || {
        if rt_ptr != 0 {
            unsafe { drop(Box::from_raw(rt_ptr as *mut JniRuntime)) };
        }
    });
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeLoadKnownHostsJson(
    mut env: JNIEnv,
    _cls: JClass,
    data_dir: JString,
) -> jstring {
    jni_guard(std::ptr::null_mut(), || {
        let Some(dir) = get_string(&mut env, &data_dir) else {
            return new_jstring(&mut env, "[]");
        };
        let hosts: Vec<_> = TrustStore::load_or_default(&PathBuf::from(dir))
            .map(|s| s.known_hosts().cloned().collect())
            .unwrap_or_default();
        let json = serde_json::to_string(&hosts).unwrap_or_else(|_| "[]".into());
        new_jstring(&mut env, &json)
    })
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeAndroidKeycodeToHid(
    _env: JNIEnv,
    _cls: JClass,
    android_keycode: jint,
) -> jint {
    keymap::android_keycode_to_hid(android_keycode).unwrap_or(0) as jint
}

#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerConnectTicket(
    mut env: JNIEnv,
    _cls: JClass,
    rt_ptr: jlong,
    data_dir: JString,
    policy_code: jint,
    relay_url: JString,
    ticket_str: JString,
    client_label: JString,
    callback: JObject,
) -> jlong {
    jni_guard(0, || {
        if rt_ptr == 0 {
            return 0;
        }
        let rt_ref = unsafe { &*(rt_ptr as *const JniRuntime) };
        let Some(dir_str) = get_string(&mut env, &data_dir) else {
            return 0;
        };
        let Some(t_str) = get_string(&mut env, &ticket_str) else {
            return 0;
        };
        let label = get_string(&mut env, &client_label).unwrap_or_else(|| "Android-NNRemote".into());
        let policy = parse_policy(policy_code, get_string(&mut env, &relay_url));
        let Ok(vm) = env.get_java_vm() else { return 0 };
        let Ok(cb_ref) = env.new_global_ref(callback) else {
            return 0;
        };

        let dir = PathBuf::from(dir_str);
        let Ok(ticket) = PairingTicket::decode(t_str.trim()) else {
            return 0;
        };
        let Ok(identity) = DeviceIdentity::load_or_create(&dir) else {
            return 0;
        };
        let rt = Arc::clone(&rt_ref.rt);
        let Ok(ep) = rt.block_on(NnEndpoint::bind(&identity, policy)) else {
            return 0;
        };
        let Ok(session) = rt.block_on(ControllerSession::connect_with_ticket(
            &ep,
            &ticket,
            label,
            PermissionMask::FULL_CONTROL,
        )) else {
            rt.block_on(ep.close());
            return 0;
        };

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
        }

        let fast_input = {
            let _enter = rt.enter();
            session.create_fast_input_sender()
        };
        let conn = session.conn.clone();
        let rx_task = spawn_controller_rx_task(&rt, conn, vm, cb_ref);
        Box::into_raw(Box::new(JniController {
            rt,
            endpoint: Some(ep),
            session: Arc::new(Mutex::new(session)),
            fast_input,
            rx_task,
        })) as jlong
    })
}

#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerConnectPersisted(
    mut env: JNIEnv,
    _cls: JClass,
    rt_ptr: jlong,
    data_dir: JString,
    policy_code: jint,
    relay_url: JString,
    host_id_str: JString,
    client_label: JString,
    callback: JObject,
) -> jlong {
    jni_guard(0, || {
        if rt_ptr == 0 {
            return 0;
        }
        let rt_ref = unsafe { &*(rt_ptr as *const JniRuntime) };
        let Some(dir_str) = get_string(&mut env, &data_dir) else {
            return 0;
        };
        let Some(hid_str) = get_string(&mut env, &host_id_str) else {
            return 0;
        };
        let label = get_string(&mut env, &client_label).unwrap_or_else(|| "Android-NNRemote".into());
        let policy = parse_policy(policy_code, get_string(&mut env, &relay_url));
        let Ok(vm) = env.get_java_vm() else { return 0 };
        let Ok(cb_ref) = env.new_global_ref(callback) else {
            return 0;
        };

        let dir = PathBuf::from(dir_str);
        let Ok(host_id) = hid_str.trim().parse::<EndpointId>() else {
            return 0;
        };
        let Ok(store) = TrustStore::load_or_default(&dir) else {
            return 0;
        };
        let Some(rec) = store.get_known_host(&host_id).cloned() else {
            return 0;
        };
        let mut target = EndpointAddr::new(host_id);
        for s in &rec.direct_addrs {
            target = target.with_ip_addr(*s);
        }
        for u in &rec.relay_urls {
            if let Ok(parsed) = u.parse() {
                target = target.with_relay_url(parsed);
            }
        }
        let Ok(identity) = DeviceIdentity::load_or_create(&dir) else {
            return 0;
        };
        let rt = Arc::clone(&rt_ref.rt);
        let Ok(ep) = rt.block_on(NnEndpoint::bind(&identity, policy)) else {
            return 0;
        };
        let Ok(session) = rt.block_on(ControllerSession::connect_persisted(
            &ep,
            &target,
            label,
            PermissionMask::FULL_CONTROL,
        )) else {
            rt.block_on(ep.close());
            return 0;
        };

        let fast_input = {
            let _enter = rt.enter();
            session.create_fast_input_sender()
        };
        let conn = session.conn.clone();
        let rx_task = spawn_controller_rx_task(&rt, conn, vm, cb_ref);
        Box::into_raw(Box::new(JniController {
            rt,
            endpoint: Some(ep),
            session: Arc::new(Mutex::new(session)),
            fast_input,
            rx_task,
        })) as jlong
    })
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerListWindowsJson(
    mut env: JNIEnv,
    _cls: JClass,
    ctrl_ptr: jlong,
) -> jstring {
    jni_guard(std::ptr::null_mut(), || {
        if ctrl_ptr == 0 {
            return new_jstring(&mut env, "[]");
        }
        let c = unsafe { &*(ctrl_ptr as *const JniController) };
        let list = c
            .rt
            .block_on(async { c.session.lock().await.list_windows().await })
            .unwrap_or_default();
        let json = serde_json::to_string(&list).unwrap_or_else(|_| "[]".into());
        new_jstring(&mut env, &json)
    })
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerPathsJson(
    mut env: JNIEnv,
    _cls: JClass,
    ctrl_ptr: jlong,
) -> jstring {
    jni_guard(std::ptr::null_mut(), || {
        if ctrl_ptr == 0 {
            return new_jstring(&mut env, "[]");
        }
        let c = unsafe { &*(ctrl_ptr as *const JniController) };
        let paths = c.rt.block_on(async { c.session.lock().await.paths() });
        let json = serde_json::to_string(&paths).unwrap_or_else(|_| "[]".into());
        new_jstring(&mut env, &json)
    })
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerSubscribe(
    env: JNIEnv,
    _cls: JClass,
    ctrl_ptr: jlong,
    is_display: jboolean,
    target_id: jlong,
    prefer_hevc: jboolean,
) -> jlongArray {
    jni_guard(std::ptr::null_mut(), || {
        if ctrl_ptr == 0 {
            return std::ptr::null_mut();
        }
        let c = unsafe { &*(ctrl_ptr as *const JniController) };
        let scope = if is_display != 0 {
            ShareScope::Display {
                display_id: target_id as u32,
            }
        } else {
            ShareScope::SingleWindow {
                window_id: target_id as u64,
            }
        };
        let pref = if prefer_hevc != 0 {
            Some(VideoCodec::Hevc8BitMain)
        } else {
            Some(VideoCodec::H264_8Bit)
        };
        let Ok((w, g, prof)) = c
            .rt
            .block_on(async { c.session.lock().await.subscribe_target(scope, pref).await })
        else {
            return std::ptr::null_mut();
        };
        let Ok(arr) = env.new_long_array(3) else {
            return std::ptr::null_mut();
        };
        let vals = [w as jlong, g as jlong, prof.codec as jlong];
        if env.set_long_array_region(&arr, 0, &vals).is_err() {
            return std::ptr::null_mut();
        }
        arr.into_raw()
    })
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerUnsubscribe(
    _env: JNIEnv,
    _cls: JClass,
    ctrl_ptr: jlong,
    window_epoch: jlong,
) {
    jni_guard((), || {
        if ctrl_ptr == 0 {
            return;
        }
        let c = unsafe { &*(ctrl_ptr as *const JniController) };
        let _ = c
            .rt
            .block_on(async { c.session.lock().await.unsubscribe_target(window_epoch as u64).await });
    });
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerAcquireLease(
    _env: JNIEnv,
    _cls: JClass,
    ctrl_ptr: jlong,
    ttl_ms: jlong,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        if ctrl_ptr == 0 {
            return JNI_FALSE;
        }
        let c = unsafe { &*(ctrl_ptr as *const JniController) };
        if c.rt
            .block_on(async { c.session.lock().await.acquire_input_lease(ttl_ms as u64).await })
            .is_ok()
        {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerRequestKeyFrame(
    _env: JNIEnv,
    _cls: JClass,
    ctrl_ptr: jlong,
    window_epoch: jlong,
) {
    jni_guard((), || {
        if ctrl_ptr == 0 {
            return;
        }
        let c = unsafe { &*(ctrl_ptr as *const JniController) };
        let _ = c.rt.block_on(async {
            c.session
                .lock()
                .await
                .request_keyframe(window_epoch as u64, false)
                .await
        });
    });
}

#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerSendInput(
    mut env: JNIEnv,
    _cls: JClass,
    ctrl_ptr: jlong,
    window_epoch: jlong,
    geometry_epoch: jlong,
    seq: jlong,
    action_kind: jint,
    button: jint,
    scancode: jint,
    norm_x: jfloat,
    norm_y: jfloat,
    delta_x: jfloat,
    delta_y: jfloat,
    utf8_text: JString,
) {
    jni_guard((), || {
        if ctrl_ptr == 0 {
            return;
        }
        let c = unsafe { &*(ctrl_ptr as *const JniController) };
        let action = match action_kind {
            1 => InputAction::KeyDown { scancode: scancode as u32 },
            2 => InputAction::KeyUp { scancode: scancode as u32 },
            3 => InputAction::MouseMove { norm_x, norm_y },
            4 => InputAction::MouseDown { button: button as u8, norm_x, norm_y },
            5 => InputAction::MouseUp { button: button as u8, norm_x, norm_y },
            6 => InputAction::MouseClick { button: button as u8, norm_x, norm_y },
            7 => InputAction::Scroll { delta_x, delta_y, norm_x, norm_y },
            8 => InputAction::ImeCommit {
                utf8: get_string(&mut env, &utf8_text).unwrap_or_default(),
            },
            _ => return,
        };
        let _ = c.fast_input.send_fast(
            window_epoch as u64,
            geometry_epoch as u64,
            seq as u64,
            action,
        );
    });
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerSendClipboard(
    mut env: JNIEnv,
    _cls: JClass,
    ctrl_ptr: jlong,
    text: JString,
) {
    jni_guard((), || {
        if ctrl_ptr == 0 {
            return;
        }
        let Some(txt) = get_string(&mut env, &text) else {
            return;
        };
        let c = unsafe { &*(ctrl_ptr as *const JniController) };
        let _ = c
            .rt
            .block_on(async { c.session.lock().await.send_clipboard_text(txt).await });
    });
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerDisconnect(
    _env: JNIEnv,
    _cls: JClass,
    ctrl_ptr: jlong,
) {
    jni_guard((), || {
        if ctrl_ptr == 0 {
            return;
        }
        let mut c = unsafe { Box::from_raw(ctrl_ptr as *mut JniController) };
        c.rx_task.abort();
        if let Some(ep) = c.endpoint.take() {
            c.rt.block_on(ep.close());
        }
    });
}

// ==================== Android 被控端（Host Mode）JNI ====================

#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeHostStart(
    mut env: JNIEnv,
    _cls: JClass,
    rt_ptr: jlong,
    data_dir: JString,
    policy_code: jint,
    relay_url: JString,
    support_hevc: jboolean,
    callback: JObject,
) -> jlong {
    jni_guard(0, || {
        if rt_ptr == 0 {
            return 0;
        }
        let rt_ref = unsafe { &*(rt_ptr as *const JniRuntime) };
        let Some(dir_str) = get_string(&mut env, &data_dir) else {
            return 0;
        };
        let policy = parse_policy(policy_code, get_string(&mut env, &relay_url));
        let Ok(vm) = env.get_java_vm() else { return 0 };
        let Ok(cb_ref) = env.new_global_ref(callback) else {
            return 0;
        };

        let dir = PathBuf::from(dir_str);
        let Ok(identity) = DeviceIdentity::load_or_create(&dir) else {
            return 0;
        };
        let trust = TrustStore::load_or_default(&dir).unwrap_or_default();
        let rt = Arc::clone(&rt_ref.rt);
        let Ok(ep) = rt.block_on(NnEndpoint::bind(&identity, policy)) else {
            return 0;
        };
        let endpoint_id = ep.id().to_string();
        let mut hs = HostState::new(ep.id(), trust);
        hs.trust_save_dir = Some(dir.clone());
        hs.host_capabilities = CodecCapabilities {
            h264_8bit: true,
            hevc_8bit_main: support_hevc != 0,
            hevc_10bit_main10: false,
            max_width: 3840,
            max_height: 2160,
            max_fps: 60,
        };
        hs.hooks = Some(Arc::new(JniHostHooks {
            vm,
            callback: cb_ref,
        }));
        let video_tx = hs.video_sender();
        let state = Arc::new(Mutex::new(hs));
        let ep_accept = ep.endpoint().clone();
        let st_accept = Arc::clone(&state);
        let save_dir = dir;
        let accept_task = rt.spawn(async move {
            while let Some(inc) = ep_accept.accept().await {
                let st = Arc::clone(&st_accept);
                let d = save_dir.clone();
                tokio::spawn(async move {
                    if let Ok(conn) = inc.await {
                        if handle_host_connection(conn, Arc::clone(&st)).await.is_ok() {
                            let snap = st.lock().await.trust.clone();
                            let _ = snap.save(&d);
                        }
                    }
                });
            }
        });

        Box::into_raw(Box::new(JniHost {
            rt,
            endpoint: Some(ep),
            endpoint_id,
            state,
            video_tx,
            accept_task,
            segment_seq: AtomicU64::new(0),
            frame_seq: AtomicU64::new(0),
        })) as jlong
    })
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeHostEndpointId(
    mut env: JNIEnv,
    _cls: JClass,
    host_ptr: jlong,
) -> jstring {
    jni_guard(std::ptr::null_mut(), || {
        if host_ptr == 0 {
            return new_jstring(&mut env, "");
        }
        let h = unsafe { &*(host_ptr as *const JniHost) };
        new_jstring(&mut env, &h.endpoint_id)
    })
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeHostIssueTicket(
    mut env: JNIEnv,
    _cls: JClass,
    host_ptr: jlong,
    ttl_secs: jlong,
    read_only: jboolean,
) -> jstring {
    jni_guard(std::ptr::null_mut(), || {
        if host_ptr == 0 {
            return new_jstring(&mut env, "");
        }
        let h = unsafe { &*(host_ptr as *const JniHost) };
        let Some(ep) = h.endpoint.as_ref() else {
            return new_jstring(&mut env, "");
        };
        let perms = if read_only != 0 {
            PermissionMask::READ_ONLY
        } else {
            PermissionMask::FULL_CONTROL
        };
        let Ok(ticket) = ep.issue_ticket(ttl_secs.max(30) as u64, perms) else {
            return new_jstring(&mut env, "");
        };
        let Ok(encoded) = ticket.encode() else {
            return new_jstring(&mut env, "");
        };
        h.rt.block_on(async {
            // Match the desktop "New code" action. Previous unused codes must retire.
            h.state.lock().await.tickets.replace_active(ticket);
        });
        new_jstring(&mut env, &encoded)
    })
}

#[allow(clippy::too_many_arguments)]
#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeHostPublishVideoFrame(
    env: JNIEnv,
    _cls: JClass,
    host_ptr: jlong,
    window_epoch: jlong,
    pts_us: jlong,
    codec_code: jint,
    is_idr: jboolean,
    coded_w: jint,
    coded_h: jint,
    vis_w: jint,
    vis_h: jint,
    data: JByteArray,
) {
    jni_guard((), || {
        if host_ptr == 0 {
            return;
        }
        let h = unsafe { &*(host_ptr as *const JniHost) };
        let Ok(bytes) = env.convert_byte_array(data) else {
            return;
        };
        let seg = if is_idr != 0 || h.segment_seq.load(Ordering::Acquire) == 0 {
            h.segment_seq.fetch_add(1, Ordering::AcqRel) + 1
        } else {
            h.segment_seq.load(Ordering::Acquire)
        };
        let seq = h.frame_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let codec = VideoCodec::from_u8(codec_code as u8).unwrap_or(VideoCodec::H264_8Bit);
        let au = Arc::new(EncodedAccessUnit {
            window_epoch: window_epoch as u64,
            geometry_epoch: 1,
            codec_config_gen: 1,
            segment_id: seg,
            frame_seq: seq,
            pts_us: pts_us as u64,
            codec,
            kind: if is_idr != 0 {
                FrameKind::IdrWithConfig
            } else {
                FrameKind::Predicted
            },
            coded_width: coded_w as u16,
            coded_height: coded_h as u16,
            visible_width: vis_w as u16,
            visible_height: vis_h as u16,
            payload: Bytes::from(bytes),
        });
        // 100% 无锁广播：零 Mutex 竞争、零 block_on
        let _ = h.video_tx.send(au);
    });
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeHostSendClipboard(
    mut env: JNIEnv,
    _cls: JClass,
    host_ptr: jlong,
    text: JString,
) {
    jni_guard((), || {
        if host_ptr == 0 {
            return;
        }
        let Some(txt) = get_string(&mut env, &text) else {
            return;
        };
        let h = unsafe { &*(host_ptr as *const JniHost) };
        h.rt.block_on(async {
            h.state.lock().await.publish_clipboard_text(txt);
        });
    });
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeHostStop(
    _env: JNIEnv,
    _cls: JClass,
    host_ptr: jlong,
) {
    jni_guard((), || {
        if host_ptr == 0 {
            return;
        }
        let mut h = unsafe { Box::from_raw(host_ptr as *mut JniHost) };
        h.accept_task.abort();
        if let Some(ep) = h.endpoint.take() {
            h.rt.block_on(ep.close());
        }
    });
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerGetDisplayScaleJson(
    mut env: JNIEnv,
    _cls: JClass,
    ctrl_ptr: jlong,
    display_index: jint,
) -> jstring {
    jni_guard(std::ptr::null_mut(), || {
        if ctrl_ptr == 0 {
            return std::ptr::null_mut();
        }
        let c = unsafe { &*(ctrl_ptr as *const JniController) };
        let Ok(info) = c.rt.block_on(async {
            c.session
                .lock()
                .await
                .get_display_scale(display_index.max(0) as u32)
                .await
        }) else {
            return std::ptr::null_mut();
        };
        let Ok(json) = serde_json::to_string(&info) else {
            return std::ptr::null_mut();
        };
        new_jstring(&mut env, &json)
    })
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerSetDisplayScaleJson(
    mut env: JNIEnv,
    _cls: JClass,
    ctrl_ptr: jlong,
    display_index: jint,
    scale_pct: jint,
) -> jstring {
    jni_guard(std::ptr::null_mut(), || {
        if ctrl_ptr == 0 {
            return std::ptr::null_mut();
        }
        let c = unsafe { &*(ctrl_ptr as *const JniController) };
        let Ok(info) = c.rt.block_on(async {
            c.session
                .lock()
                .await
                .set_display_scale(display_index.max(0) as u32, scale_pct.max(100) as u32)
                .await
        }) else {
            return std::ptr::null_mut();
        };
        let Ok(json) = serde_json::to_string(&info) else {
            return std::ptr::null_mut();
        };
        new_jstring(&mut env, &json)
    })
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerGetDisplayModesJson(
    mut env: JNIEnv,
    _cls: JClass,
    ctrl_ptr: jlong,
    display_index: jint,
) -> jstring {
    jni_guard(std::ptr::null_mut(), || {
        if ctrl_ptr == 0 {
            return std::ptr::null_mut();
        }
        let c = unsafe { &*(ctrl_ptr as *const JniController) };
        let Ok(info) = c.rt.block_on(async {
            c.session
                .lock()
                .await
                .get_display_modes(display_index.max(0) as u32)
                .await
        }) else {
            return std::ptr::null_mut();
        };
        let Ok(json) = serde_json::to_string(&info) else {
            return std::ptr::null_mut();
        };
        new_jstring(&mut env, &json)
    })
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerSetDisplayModeJson(
    mut env: JNIEnv,
    _cls: JClass,
    ctrl_ptr: jlong,
    display_index: jint,
    width: jint,
    height: jint,
    refresh_hz: jint,
    restore_on_disconnect: jboolean,
) -> jstring {
    jni_guard(std::ptr::null_mut(), || {
        if ctrl_ptr == 0 {
            return std::ptr::null_mut();
        }
        let c = unsafe { &*(ctrl_ptr as *const JniController) };
        let Ok(info) = c.rt.block_on(async {
            c.session
                .lock()
                .await
                .set_display_mode(
                    display_index.max(0) as u32,
                    width.max(0) as u32,
                    height.max(0) as u32,
                    refresh_hz.max(0) as u32,
                    restore_on_disconnect != JNI_FALSE,
                )
                .await
        }) else {
            return std::ptr::null_mut();
        };
        let Ok(json) = serde_json::to_string(&info) else {
            return std::ptr::null_mut();
        };
        new_jstring(&mut env, &json)
    })
}

#[no_mangle]
pub extern "system" fn Java_dev_nnremote_android_NNCoreJni_nativeControllerSetStreamPrefs(
    _env: JNIEnv,
    _cls: JClass,
    ctrl_ptr: jlong,
    max_fps: jint,
    max_bitrate_mbps: jint,
    show_remote_cursor: jboolean,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        if ctrl_ptr == 0 {
            return JNI_FALSE;
        }
        let c = unsafe { &*(ctrl_ptr as *const JniController) };
        let prefs = nn_core::StreamPreferences {
            max_fps: max_fps.max(0) as u32,
            max_bitrate_mbps: max_bitrate_mbps.max(0) as u32,
            show_remote_cursor: show_remote_cursor != JNI_FALSE,
        };
        if c.rt
            .block_on(async { c.session.lock().await.set_stream_preferences(prefs).await })
            .is_ok()
        {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

// 静默使用 jbyte 保持类型导入整洁
const _: jbyte = 0;
