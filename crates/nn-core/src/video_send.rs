//! One bounded writer per subscription. The encoder never waits on a connection or a driver.
use crate::{
    media::{write_video_frame_with_buf, VideoFrameHeader},
    proto::{StreamKind, MAX_VIDEO_FRAME_BYTES},
    EncodedAccessUnit, EnqueueDecision, FrameKind, HostHooks, IdrController,
    NegotiatedVideoProfile, ShareScope, StreamPreferences, SubscriberVideoQueue,
    VideoSegmentHeader, STREAM_PRIORITY_VIDEO, VIDEO_RESET_STALE_SEGMENT,
};
use iroh::endpoint::{Connection, SendStream};
use nn_video_trace::{record, Stage};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Notify, OwnedSemaphorePermit, Semaphore};

pub(crate) const MAX_WINDOWS: usize = 4;
pub(crate) const QUEUE_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const QUEUE_FRAMES: usize = 4;
pub(crate) const QUEUE_FRAMES_HIGH_FPS: usize = 6;
const COOLDOWN: Duration = Duration::from_millis(500);
const RETRY: Duration = Duration::from_millis(900);

pub(crate) fn steady_queue_frames(fps: u32) -> usize {
    if fps > 60 {
        QUEUE_FRAMES_HIGH_FPS
    } else {
        QUEUE_FRAMES
    }
}

/// An opaque, single-use local capture ID. Only the subscription ID is sent to the peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureSpec {
    pub id: u64,
    pub scope: ShareScope,
    pub instance: Option<(u32, u64)>,
    pub profile: NegotiatedVideoProfile,
    pub prefs: StreamPreferences,
}

#[derive(Default)]
pub(crate) struct Feedback {
    pub congestion: AtomicU32,
    pub fec: AtomicU8,
    pub srtt_us: AtomicU64,
    pub content_bytes: AtomicU64,
    pub key_bytes: AtomicU64,
    pub fec_data_copy_bytes: AtomicU64,
    pub repair_bytes: AtomicU64,
    pub bitrate_cap: AtomicU32,
}

#[derive(Default)]
struct Sequence {
    segment: u64,
    frame: u64,
    pts: u64,
    offset: u64,
    config: u32,
    geometry: u64,
    source: Option<(u64, u32, u64, u16, u16)>,
    dimensions: Option<(u16, u16)>,
    last_codec: Option<crate::VideoCodec>,
    last_color: Option<crate::VideoColorSpace>,
}

/// All changes to this map are short, synchronous transactions. No lock is held across I/O.
#[derive(Clone)]
pub struct VideoPublisher {
    pub(crate) targets: Arc<Mutex<HashMap<u64, Target>>>,
    pub(crate) capacity: Arc<Semaphore>,
}

impl Default for VideoPublisher {
    fn default() -> Self {
        Self {
            targets: Default::default(),
            capacity: Arc::new(Semaphore::new(12)),
        }
    }
}

pub(crate) struct Target {
    pub spec: CaptureSpec,
    pub lanes: HashMap<u64, Arc<Lane>>,
    clock: Sequence,
    recovery: Arc<Recovery>,
    pub available: bool,
    catalog_blocked: bool,
}

impl Target {
    pub fn new(spec: CaptureSpec, hooks: Option<&Arc<dyn HostHooks>>) -> Self {
        let recovery = Arc::new(Recovery {
            id: spec.id,
            hooks: hooks.map(Arc::downgrade),
            gate: Mutex::new(IdrController::new(
                COOLDOWN, 10_000_000, 1_200_000, 500_000_000,
            )),
        });
        Self {
            spec,
            clock: Sequence {
                geometry: 1,
                ..Default::default()
            },
            lanes: HashMap::new(),
            recovery,
            available: true,
            catalog_blocked: false,
        }
    }

    pub fn attach(&mut self, sid: u64, lane: Arc<Lane>) {
        record(Stage::Route, lane.epoch, 0, 0, 0, self.spec.id);
        lane.set_steady_frames(steady_queue_frames(self.spec.profile.max_fps));
        lane.bind(self.recovery.clone());
        self.lanes.insert(sid, lane);
    }

    pub fn replace(&mut self, mut next: Target) -> Target {
        let codec_or_color_changed = self.spec.profile.codec != next.spec.profile.codec
            || self.spec.profile.color_space != next.spec.profile.color_space;
        next.clock = std::mem::take(&mut self.clock);
        next.clock.source = None;
        if codec_or_color_changed {
            // 跨编码或跨色彩热切时确保下一个分段严格递增 codec_config_gen
            next.clock.last_codec = Some(self.spec.profile.codec);
            next.clock.last_color = Some(self.spec.profile.color_space);
        }
        for (sid, lane) in self.lanes.drain() {
            next.attach(sid, lane);
        }
        next
    }

    pub fn geometry(&self) -> u64 {
        self.clock.geometry
    }

    pub fn current_config_gen(&self) -> u32 {
        self.clock.config
    }

    pub fn next_wire_config_gen_hint(&self) -> u32 {
        if self.clock.source.is_none() {
            self.clock.config.saturating_add(1)
        } else {
            self.clock.config.max(1)
        }
    }

    pub fn set_catalog_blocked(&mut self, blocked: bool) {
        if self.catalog_blocked == blocked {
            return;
        }
        self.catalog_blocked = blocked;
        if blocked {
            self.interrupt();
        } else {
            for lane in self.lanes.values() {
                lane.resume();
            }
        }
    }

    pub fn budget(&self, sid: u64, bps: u32) -> Option<u32> {
        self.lanes.get(&sid)?.budget.store(bps, Ordering::Relaxed);
        let shared = self.lanes.len() > 1;
        // Unknown or healthy viewers never inherit a single slow viewer's reduction.
        let selected = self
            .lanes
            .values()
            .map(|l| l.budget.load(Ordering::Relaxed))
            .max()
            .filter(|&v| v != u32::MAX);
        if let Some(target_bps) = selected {
            for lane in self.lanes.values() {
                let hard_cap = lane.path_hard_cap_bps.load(Ordering::Relaxed);
                let should_throttle = shared && hard_cap > 0 && target_bps > hard_cap;
                lane.set_shared_throttled(should_throttle);
            }
        }
        selected
    }

    /// Maintain wire counters across transform replacement. Never extrapolate a missing IDR.
    fn publish(&mut self, input: &EncodedAccessUnit) -> usize {
        if self.catalog_blocked {
            return 0;
        }
        let c = &mut self.clock;
        let idr = input.kind == FrameKind::IdrWithConfig;
        let src = (
            input.segment_id,
            input.codec_config_gen,
            input.geometry_epoch,
            input.visible_width,
            input.visible_height,
        );
        if input.codec != self.spec.profile.codec
            || input.payload.is_empty()
            || input.payload.len() > MAX_VIDEO_FRAME_BYTES
            || input.visible_width == 0
            || input.visible_height == 0
            || input.visible_width > input.coded_width
            || input.visible_height > input.coded_height
            || u32::from(input.visible_width) > self.spec.profile.max_width
            || u32::from(input.visible_height) > self.spec.profile.max_height
        {
            self.interrupt();
            return 0;
        }
        if c.source.is_some_and(|prev| src.0 < prev.0) {
            return 0;
        }
        if idr {
            let old = c.source;
            let codec_or_color_changed = c
                .last_codec
                .is_some_and(|prev| prev != self.spec.profile.codec)
                || c.last_color
                    .is_some_and(|prev| prev != self.spec.profile.color_space);
            if old.is_none_or(|p| (p.1, p.3, p.4) != (src.1, src.3, src.4))
                || codec_or_color_changed
            {
                c.config = c.config.saturating_add(1);
            }
            c.last_codec = Some(self.spec.profile.codec);
            c.last_color = Some(self.spec.profile.color_space);
            let dimensions = (src.3, src.4);
            if old.is_some_and(|p| p.2 != src.2) || c.dimensions.is_some_and(|d| d != dimensions) {
                c.geometry = c.geometry.saturating_add(1);
            }
            c.dimensions = Some(dimensions);
            if old.is_none() {
                c.offset = c.pts.saturating_add(1).saturating_sub(input.pts_us);
            }
            c.segment += 1;
            c.source = Some(src);
            if !self.available {
                // A restarted capture may have had no source for longer than the network
                // recovery budget. Its first *new* IDR is evidence of source recovery.
                for lane in self.lanes.values() {
                    lane.resume();
                }
            }
            self.available = true;
            self.recovery.gate.lock().unwrap().cancel_pending();
        } else if c.source != Some(src) || !self.available {
            self.interrupt();
            return 0;
        }
        c.frame += 1;
        c.pts = input
            .pts_us
            .saturating_add(c.offset)
            .max(c.pts.saturating_add(1));
        let now = Instant::now();
        let mut sent = 0;
        for lane in self.lanes.values() {
            let mut au = input.clone();
            au.window_epoch = lane.epoch;
            au.geometry_epoch = c.geometry;
            au.codec_config_gen = c.config;
            au.frame_seq = c.frame;
            au.segment_id = c.segment;
            au.pts_us = c.pts;
            if lane.enqueue(Arc::new(au), now) {
                sent += 1;
            }
        }
        sent
    }

    fn interrupt(&mut self) {
        if self.available {
            self.available = false;
            for lane in self.lanes.values() {
                lane.interrupt(false);
            }
        }
    }
}

impl VideoPublisher {
    /// The input window_epoch is the token passed to the producer, never a remote-selected key.
    pub fn send(&self, input: Arc<EncodedAccessUnit>) -> usize {
        self.targets
            .lock()
            .unwrap()
            .get_mut(&input.window_epoch)
            .map(|t| t.publish(&input))
            .unwrap_or_default()
    }

    pub fn interrupt(&self, capture_id: u64) {
        if let Some(t) = self.targets.lock().unwrap().get_mut(&capture_id) {
            t.interrupt();
        }
    }

    /// 独占单订阅目标在段首 `IdrWriting || StartupDraining` 期间返回 `true`（RD-007 前端合并背压联动）。
    pub fn is_startup_backpressured(&self, capture_id: u64) -> bool {
        self.targets
            .lock()
            .unwrap()
            .get(&capture_id)
            .is_some_and(|t| {
                t.lanes.len() == 1
                    && t.lanes
                        .values()
                        .next()
                        .is_some_and(|l| l.is_in_startup_phase())
            })
    }
}

struct Recovery {
    id: u64,
    hooks: Option<Weak<dyn HostHooks>>,
    gate: Mutex<IdrController>,
}

struct Pending {
    queue: SubscriberVideoQueue,
    generation: u64,
    recovery: Option<Arc<Recovery>>,
    due: Option<Instant>,
    attempts: u8,
    healthy_since: Option<Instant>,
    suspended: bool,
    connected: bool,
}

impl Pending {
    fn request(&mut self, now: Instant) {
        if !self.connected || self.suspended {
            return;
        }
        if self
            .healthy_since
            .is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(2))
        {
            self.attempts = 0;
        }
        self.due.get_or_insert(now);
    }

    fn emit_due(&mut self, now: Instant) -> Option<Arc<Recovery>> {
        if self.due.is_none_or(|d| d > now) {
            return None;
        }
        if self.attempts >= 3 {
            self.due = None;
            // Three requests without a usable chain suspend only this subscription.
            // A healthy viewer explicitly requesting an IDR must keep receiving P frames.
            self.suspended = self.queue.is_awaiting_idr();
            return None;
        }
        let recovery = self.recovery.as_ref()?;
        let mut gate = recovery.gate.lock().unwrap();
        // Congestion is already consumed by the connection ABR, never lower shared bitrate here.
        gate.request_recovery(false);
        if !gate.poll_should_emit_idr(now) {
            self.due = gate.pending_deadline(now);
            return None;
        }
        self.due = Some(now + RETRY);
        self.attempts += 1;
        Some(recovery.clone())
    }
}

pub(crate) struct Lane {
    pub epoch: u64,
    state: Mutex<Pending>,
    work: Notify,
    cancel: watch::Sender<u64>,
    load: Arc<Feedback>,
    _permit: OwnedSemaphorePermit,
    fec_slot: Arc<Semaphore>,
    budget: AtomicU32,
    path_hard_cap_bps: AtomicU32,
    throttled_for_shared: std::sync::atomic::AtomicBool,
}

impl Lane {
    pub fn new(epoch: u64, load: Arc<Feedback>, permit: OwnedSemaphorePermit) -> Arc<Self> {
        Arc::new(Self {
            epoch,
            load,
            budget: AtomicU32::new(u32::MAX),
            path_hard_cap_bps: AtomicU32::new(0),
            throttled_for_shared: std::sync::atomic::AtomicBool::new(false),
            _permit: permit,
            work: Notify::new(),
            cancel: watch::channel(0).0,
            fec_slot: Arc::new(Semaphore::new(1)),
            state: Mutex::new(Pending {
                queue: SubscriberVideoQueue::new(QUEUE_BYTES, QUEUE_FRAMES),
                generation: 0,
                recovery: None,
                due: None,
                attempts: 0,
                healthy_since: None,
                suspended: false,
                connected: true,
            }),
        })
    }

    pub fn set_steady_frames(&self, frames: usize) {
        self.state.lock().unwrap().queue.set_steady_frames(frames);
    }

    pub fn is_in_startup_phase(&self) -> bool {
        self.state.lock().unwrap().queue.is_in_startup_phase()
    }

    pub fn set_path_hard_cap(&self, hard_cap_bps: u32) {
        self.path_hard_cap_bps
            .store(hard_cap_bps, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn is_shared_throttled(&self) -> bool {
        self.throttled_for_shared.load(Ordering::Relaxed)
    }

    pub fn set_shared_throttled(&self, throttled: bool) {
        let prev = self.throttled_for_shared.swap(throttled, Ordering::AcqRel);
        if throttled && !prev {
            let mut p = self.state.lock().unwrap();
            self.reset(&mut p);
            p.due = None;
            self.work.notify_one();
        } else if !throttled && prev {
            self.resume();
        }
    }

    fn bind(&self, target: Arc<Recovery>) {
        let mut p = self.state.lock().unwrap();
        self.reset(&mut p);
        self.budget.store(u32::MAX, Ordering::Relaxed);
        p.recovery = Some(target);
        p.attempts = 0;
        p.suspended = false;
        p.healthy_since = None;
        p.due = Some(Instant::now());
        self.work.notify_one();
    }

    pub fn busy(&self) -> bool {
        self.state.lock().unwrap().queue.has_pending()
    }

    fn reset(&self, p: &mut Pending) {
        p.generation += 1;
        p.queue.mark_chain_broken();
        self.cancel.send_replace(p.generation);
    }

    pub fn close(&self) {
        let mut p = self.state.lock().unwrap();
        p.connected = false;
        p.recovery = None;
        p.due = None;
        self.reset(&mut p);
        self.work.notify_one();
    }

    fn resume(&self) {
        let mut p = self.state.lock().unwrap();
        p.attempts = 0;
        p.suspended = false;
        p.request(Instant::now());
        self.work.notify_one();
    }

    pub fn request_idr(&self) {
        let mut p = self.state.lock().unwrap();
        p.request(Instant::now());
        self.work.notify_one();
    }

    pub fn interrupt(&self, congestion: bool) {
        let mut p = self.state.lock().unwrap();
        self.broken(&mut p, congestion);
    }

    fn broken(&self, p: &mut Pending, congestion: bool) {
        if !p.connected {
            return;
        }
        if congestion {
            self.load.congestion.fetch_add(1, Ordering::Relaxed);
        }
        record(
            Stage::Reset,
            self.epoch,
            p.queue.active_segment_id(),
            p.generation,
            0,
            congestion as u64,
        );
        self.reset(p);
        p.request(Instant::now());
        p.healthy_since = None;
        self.work.notify_one();
    }

    fn enqueue(&self, au: Arc<EncodedAccessUnit>, now: Instant) -> bool {
        if self.throttled_for_shared.load(Ordering::Acquire) {
            return false;
        }
        let mut p = self.state.lock().unwrap();
        if !p.connected || p.suspended {
            return false;
        }
        let idr = au.kind == FrameKind::IdrWithConfig;
        if !idr && p.queue.is_awaiting_idr() {
            return false;
        }
        // A complete, drained segment can FIN normally. Never finish a partial old segment.
        if idr && p.queue.has_pending() {
            self.reset(&mut p);
        }
        let srtt = Duration::from_micros(self.load.srtt_us.load(Ordering::Relaxed));
        let (seg, seq, pts) = (au.segment_id, au.frame_seq, au.pts_us);
        match p.queue.push_with_srtt(au, now, srtt) {
            EnqueueDecision::PausedAwaitingIdr => {
                self.broken(&mut p, true);
                return false;
            }
            EnqueueDecision::DroppedNonReference => return false,
            EnqueueDecision::RecoveredWithNewIdr => {
                p.due = None;
            }
            EnqueueDecision::Enqueued => {}
        }
        record(
            Stage::Queue,
            self.epoch,
            seg,
            seq,
            pts,
            p.queue.queued_bytes() as u64,
        );
        self.work.notify_one();
        true
    }

    pub fn start(self: &Arc<Self>, conn: Connection) {
        let lane = self.clone();
        tokio::spawn(async move { lane.pump(conn).await });
    }

    async fn pump(self: Arc<Self>, conn: Connection) {
        let mut stream: Option<SendStream> = None;
        let mut change = self.cancel.subscribe();
        let mut written_segment = 0;
        let mut scratch = Vec::with_capacity(128 * 1024 + 64);
        let mut generation = *change.borrow_and_update();
        loop {
            let srtt = Duration::from_micros(self.load.srtt_us.load(Ordering::Relaxed));
            let (next, due, request) = {
                let mut p = self.state.lock().unwrap();
                if !p.connected {
                    break;
                }
                if generation != p.generation {
                    generation = *change.borrow_and_update();
                    reset_stream(&mut stream);
                }
                let now = Instant::now();
                let request = p.emit_due(now);
                (p.queue.begin_write_at(now, srtt), p.due, request)
            };
            if let Some(target) = request {
                if let Some(h) = target.hooks.as_ref().and_then(Weak::upgrade) {
                    record(Stage::Recovery, self.epoch, 0, 0, 0, 0);
                    h.on_keyframe_requested(target.id, false);
                }
            }
            let Some((au, entered, deadline)) = next else {
                tokio::select! {
                    biased;
                    _ = conn.closed() => break,
                    _ = change.changed() => {},
                    _ = self.work.notified() => {},
                    _ = async {
                        match due {
                            Some(t) => tokio::time::sleep_until(t.into()).await,
                            None => std::future::pending().await,
                        }
                    } => {},
                    _ = async {
                        if let Some(tx) = stream.as_ref() { let _ = tx.stopped().await; }
                        else { std::future::pending::<()>().await; }
                    } => {
                        let mut p = self.state.lock().unwrap();
                        if p.generation == generation && p.queue.active_segment_id() == written_segment {
                            self.broken(&mut p,false);
                        }
                        reset_stream(&mut stream);
                    }
                }
                continue;
            };
            let mut phase = 0;
            let ok = tokio::select! {
                biased;
                _ = change.changed() => false,
                _ = tokio::time::sleep_until(deadline.into()) => false,
                result = write_one(&conn,&mut stream,&au,&mut scratch,&mut phase,deadline) => result && Instant::now() < deadline,
            };
            let t_done = Instant::now();
            let mut p = self.state.lock().unwrap();
            let srtt_done = Duration::from_micros(self.load.srtt_us.load(Ordering::Relaxed));
            p.queue.end_write_at(t_done, srtt_done);
            if !ok || generation != p.generation {
                reset_stream(&mut stream);
                if p.generation == generation {
                    record(
                        Stage::Late,
                        self.epoch,
                        au.segment_id,
                        au.frame_seq,
                        phase,
                        entered.elapsed().as_micros() as u64,
                    );
                    self.broken(&mut p, true);
                }
                continue;
            }
            written_segment = au.segment_id;
            record(
                Stage::Write,
                self.epoch,
                au.segment_id,
                au.frame_seq,
                au.pts_us,
                entered.elapsed().as_micros() as u64,
            );
            if au.kind == FrameKind::IdrWithConfig {
                p.healthy_since.get_or_insert_with(Instant::now);
                self.load
                    .key_bytes
                    .fetch_add(au.payload.len() as u64, Ordering::Relaxed);
            } else {
                self.load
                    .content_bytes
                    .fetch_add(au.payload.len() as u64, Ordering::Relaxed);
            }
            drop(p);
            self.try_fec(&conn, au, generation, deadline);
        }
        reset_stream(&mut stream);
    }

    fn try_fec(
        self: &Arc<Self>,
        conn: &Connection,
        au: Arc<EncodedAccessUnit>,
        generation: u64,
        deadline: Instant,
    ) {
        let ratio = self.load.fec.load(Ordering::Relaxed);
        // §4.2 / §7.2: 大帧 (> 216,000 B) 与 IDR 仅走 QUIC 可靠流，不发送 FEC 冗余副本。
        if ratio == 0
            || au.kind == FrameKind::IdrWithConfig
            || au.payload.len() > crate::MAX_FEC_FRAME_BYTES
        {
            return;
        }
        let Ok(slot) = self.fec_slot.clone().try_acquire_owned() else {
            return;
        };
        let Some(mtu) = conn.max_datagram_size() else {
            return;
        };
        let lane = self.clone();
        let conn = conn.clone();
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            if Instant::now() >= deadline {
                return;
            }
            let Ok(shards) = crate::encode_au_to_fec_datagrams_with_mtu(&au, ratio, mtu) else {
                return;
            };
            for data in shards {
                let is_parity = crate::FecShardHeader::decode(&data)
                    .map(|h| h.shard_index >= h.data_shards)
                    .unwrap_or(true);
                let p = lane.state.lock().unwrap();
                if !p.connected
                    || p.generation != generation
                    || p.queue.active_segment_id() != au.segment_id
                    || Instant::now() >= deadline
                {
                    return;
                }
                let len = data.len();
                if conn.send_datagram(data).is_err() {
                    break;
                }
                if is_parity {
                    lane.load
                        .repair_bytes
                        .fetch_add(len as u64, Ordering::Relaxed);
                } else {
                    lane.load
                        .fec_data_copy_bytes
                        .fetch_add(len as u64, Ordering::Relaxed);
                }
            }
        });
    }
}

fn reset_stream(stream: &mut Option<SendStream>) {
    if let Some(mut tx) = stream.take() {
        let _ = tx.reset(VIDEO_RESET_STALE_SEGMENT.into());
    }
}

async fn write_one(
    conn: &Connection,
    stream: &mut Option<SendStream>,
    au: &EncodedAccessUnit,
    scratch: &mut Vec<u8>,
    phase: &mut u64,
    deadline: Instant,
) -> bool {
    if Instant::now() >= deadline || au.payload.len() > MAX_VIDEO_FRAME_BYTES {
        return false;
    }
    if au.kind == FrameKind::IdrWithConfig {
        if let Some(mut old) = stream.take() {
            let _ = old.finish();
        }
        *phase = 1;
        let Ok(tx) = conn.open_uni().await else {
            return false;
        };
        let _ = tx.set_priority(STREAM_PRIORITY_VIDEO);
        *stream = Some(tx);
        *phase = 2;
        let tx = stream.as_mut().unwrap();
        let seg_hdr = VideoSegmentHeader {
            window_epoch: au.window_epoch,
            segment_id: au.segment_id,
            codec: au.codec,
            codec_config_gen: au.codec_config_gen,
            coded_width: au.coded_width,
            coded_height: au.coded_height,
            visible_width: au.visible_width,
            visible_height: au.visible_height,
        };
        let frame_hdr = VideoFrameHeader {
            frame_seq: au.frame_seq,
            pts_us: au.pts_us,
            geometry_epoch: au.geometry_epoch,
            kind: au.kind,
            payload_len: au.payload.len() as u32,
        };
        // Coalesce StreamKind (1B) + VideoSegmentHeader (29B) + VideoFrameHeader (29B) +
        // first payload chunk (<= 128 KiB) into a single QUIC write to avoid runt header packets.
        const CHUNK: usize = 128 * 1024;
        let first_len = au.payload.len().min(CHUNK);
        scratch.clear();
        scratch.reserve(1 + VideoSegmentHeader::WIRE_LEN + VideoFrameHeader::WIRE_LEN + first_len);
        scratch.push(StreamKind::VideoSegment as u8);
        scratch.extend_from_slice(&seg_hdr.encode());
        scratch.extend_from_slice(&frame_hdr.encode());
        scratch.extend_from_slice(&au.payload[..first_len]);
        if tx.write_all(scratch).await.is_err() {
            return false;
        }
        *phase = 3;
        for chunk in au.payload[first_len..].chunks(CHUNK) {
            if tx.write_all(chunk).await.is_err() {
                return false;
            }
        }
        return true;
    }
    *phase = 3;
    let Some(tx) = stream.as_mut() else {
        return false;
    };
    write_video_frame_with_buf(tx, au, scratch).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VideoCodec;

    fn target() -> Target {
        Target::new(
            CaptureSpec {
                id: 100,
                scope: ShareScope::Display { display_id: 0 },
                instance: None,
                profile: NegotiatedVideoProfile {
                    codec: VideoCodec::H264_8Bit,
                    max_fps: 60,
                    max_width: 3840,
                    max_height: 2160,
                    color_space: crate::VideoColorSpace::SdrBt709,
                    sdr_white_nits: 0,
                    max_luminance_nits: 0,
                },
                prefs: StreamPreferences::default(),
            },
            None,
        )
    }
    fn lane(id: u64) -> Arc<Lane> {
        Lane::new(
            id,
            Arc::new(Feedback::default()),
            Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
        )
    }
    fn key(segment: u64) -> EncodedAccessUnit {
        EncodedAccessUnit {
            window_epoch: 100,
            segment_id: segment,
            frame_seq: segment,
            geometry_epoch: 1,
            codec_config_gen: 1,
            pts_us: segment * 10000,
            codec: VideoCodec::H264_8Bit,
            kind: FrameKind::IdrWithConfig,
            coded_width: 1920,
            coded_height: 1088,
            visible_width: 1920,
            visible_height: 1080,
            payload: bytes::Bytes::from_static(b"picture"),
        }
    }

    #[test]
    fn slow_path_never_downgrades_or_pauses_a_healthy_viewer() {
        let mut t = target();
        let a = lane(4);
        let b = lane(5);
        t.attach(10, a.clone());
        t.attach(11, b.clone());
        assert_eq!(t.budget(10, 2_000_000), None);
        assert_eq!(t.budget(11, 10_000_000), Some(10_000_000));
        assert_eq!(t.budget(10, 1_500_000), Some(10_000_000));
        assert_eq!(t.budget(11, 3_000_000), Some(3_000_000));
        assert_eq!(t.publish(&key(1)), 2);
        let mut predicted = key(1);
        predicted.kind = FrameKind::Predicted;
        // 模拟 IDR 写出完成，回落稳态 4 槽后，a 不读取而 b 逐帧消费
        let _ = a.state.lock().unwrap().queue.begin_write_at(Instant::now(), Duration::ZERO);
        a.state.lock().unwrap().queue.end_write_at(Instant::now(), Duration::ZERO);
        let _ = b.state.lock().unwrap().queue.begin_write_at(Instant::now(), Duration::ZERO);
        b.state.lock().unwrap().queue.end_write_at(Instant::now(), Duration::ZERO);
        for _ in 0..=QUEUE_FRAMES {
            let _ = b.state.lock().unwrap().queue.pop_next();
            t.publish(&predicted);
        }
        assert!(a.state.lock().unwrap().queue.is_awaiting_idr());
        assert!(!b.state.lock().unwrap().queue.is_awaiting_idr());
        assert_eq!(a.load.congestion.load(Ordering::Relaxed), 1);
        assert_eq!(b.load.congestion.load(Ordering::Relaxed), 0);
        assert_eq!(t.publish(&predicted), 1);
        assert_eq!(t.publish(&key(2)), 2);

        // RD-023: 共享目标下中继慢路（12 Mbps 硬上限）低于直连 25 Mbps 目标时，单路节流且不拖低直连
        a.set_path_hard_cap(12_000_000);
        assert_eq!(t.budget(10, 12_000_000), Some(12_000_000));
        assert_eq!(t.budget(11, 25_000_000), Some(25_000_000));
        assert!(a.is_shared_throttled());
        assert!(!b.is_shared_throttled());
        assert_eq!(t.publish(&key(3)), 1); // 仅发给健康直连 b，不向 12M 中继超发
        // 预算回落到 12M 或切直连后恢复接入
        a.set_path_hard_cap(0);
        assert_eq!(t.budget(10, 12_000_000), Some(25_000_000));
        assert!(!a.is_shared_throttled());
        assert_eq!(t.publish(&key(4)), 2);
    }

    #[test]
    fn stale_callbacks_cannot_overwrite_catalog_revocation_or_restart_a_closed_route() {
        let mut t = target();
        let a = lane(5);
        t.attach(12, a.clone());
        assert_eq!(t.publish(&key(1)), 1);
        t.set_catalog_blocked(true);
        assert!(!t.available);
        assert_eq!(t.publish(&key(2)), 0);
        assert!(!a.busy());
        t.set_catalog_blocked(false);
        let mut delta = key(1);
        delta.kind = FrameKind::Predicted;
        assert_eq!(t.publish(&delta), 0);
        assert_eq!(t.publish(&key(3)), 1);
        assert!(t.available);
        a.close();
        assert_eq!(t.publish(&key(4)), 0);
        assert!(!a.busy());
    }

    #[test]
    fn requests_share_one_cooldown_and_an_unhealthy_lane_eventually_stops() {
        let mut t = target();
        let a = lane(1);
        let b = lane(2);
        t.attach(13, a.clone());
        t.attach(14, b.clone());
        let now = Instant::now();
        assert!(a.state.lock().unwrap().emit_due(now).is_some());
        assert!(b.state.lock().unwrap().emit_due(now).is_none());
        assert_eq!(b.state.lock().unwrap().due, Some(now + COOLDOWN));
        assert_eq!(t.publish(&key(1)), 2);
        assert!(b.state.lock().unwrap().due.is_none());
        a.interrupt(false);
        let mut p = a.state.lock().unwrap();
        assert!(p.emit_due(now + RETRY).is_some());
        assert!(p.emit_due(now + 2 * RETRY).is_some());
        assert!(p.emit_due(now + 3 * RETRY).is_none());
        assert!(p.suspended);
        assert!(!b.state.lock().unwrap().suspended);
    }
}
