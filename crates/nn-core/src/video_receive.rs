//! Receive-side subscription fences. Each connection owns this map, each window has
//! one bounded drain that serializes both reliable and repaired frames into the decoder.
use crate::{
    media::{
        clamp_sdr_white_nits, read_video_frame_header, read_video_payload,
        read_video_segment_header, VideoColorSpace,
    },
    proto::AppliedTargetProfile,
    video_send::{steady_queue_frames, MAX_WINDOWS, QUEUE_BYTES, QUEUE_FRAMES},
    ControllerSession, EncodedAccessUnit, FecFrameReassembler, FecShardHeader, FrameKind,
    NegotiatedVideoProfile, VideoCodec, VideoReceiverHub, MAX_FEC_FRAME_BYTES,
    VIDEO_RESET_STALE_SEGMENT,
};
use iroh::endpoint::{Connection, RecvStream};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Mutex as AsyncMutex, Notify};

type Sink = Arc<dyn Fn(&EncodedAccessUnit) -> bool + Send + Sync>;

#[derive(Default, Clone)]
pub(crate) struct Subscriptions {
    lanes: Arc<Mutex<HashMap<u64, Arc<ReceiveLane>>>>,
    wake: Arc<Notify>,
    sink: Arc<Mutex<Option<Sink>>>,
}

#[derive(Clone)]
pub struct VideoReceiver {
    subscriptions: Subscriptions,
    sink: Sink,
}

#[derive(Debug, Clone)]
pub struct LaneColorSnapshot {
    pub codec: VideoCodec,
    pub color_space: VideoColorSpace,
    pub sdr_white_nits: u16,
    pub max_luminance_nits: u16,
    pub codec_config_gen: u32,
}

struct ReceiveLane {
    epoch: u64,
    profile: NegotiatedVideoProfile,
    /// 受 `preferred_codec` 与双端 `Hello` 约束后的不可越权白名单（如 WebRTC 仅含 H264_8Bit）。
    allowed_codecs: Vec<VideoCodec>,
    state: Mutex<Pending>,
    // Never hold the connection registry or state lock while invoking the decoder.
    delivery: Mutex<()>,
    credit: Notify,
    changed: watch::Sender<()>,
    wake: Arc<Notify>,
    fec: Mutex<FecFrameReassembler>,
}

struct StagedCandidate {
    segment_id: u64,
    codec: VideoCodec,
    codec_config_gen: u32,
    frames: VecDeque<EncodedAccessUnit>,
}

struct Pending {
    hub: VideoReceiverHub,
    queue: VecDeque<EncodedAccessUnit>,
    reading: usize,
    reading_bytes: usize,
    delivering: Option<usize>,
    draining: bool,
    starting_decoder: bool,
    closed: bool,
    segment: Option<u64>,
    broken_through: Option<u64>,
    next_request: Option<Instant>,
    attempts: u8,
    geometry: u64,
    fps: u32,
    steady_frames: usize,
    active_codec: VideoCodec,
    active_color_space: VideoColorSpace,
    sdr_white_nits: u16,
    max_luminance_nits: u16,
    active_config_gen: u32,
    autonomous_hdr_allowed: bool,
    pending_manual_codecs: Option<Vec<VideoCodec>>,
    staged_candidate: Option<StagedCandidate>,
}

impl Default for Pending {
    fn default() -> Self {
        Self {
            hub: VideoReceiverHub::default(),
            queue: VecDeque::new(),
            reading: 0,
            reading_bytes: 0,
            delivering: None,
            draining: false,
            starting_decoder: false,
            closed: false,
            segment: None,
            broken_through: None,
            next_request: None,
            attempts: 0,
            geometry: 0,
            fps: 60,
            steady_frames: QUEUE_FRAMES,
            active_codec: VideoCodec::H264_8Bit,
            active_color_space: VideoColorSpace::SdrBt709,
            sdr_white_nits: 203,
            max_luminance_nits: 0,
            active_config_gen: 0,
            autonomous_hdr_allowed: false,
            pending_manual_codecs: None,
            staged_candidate: None,
        }
    }
}

impl Pending {
    fn obsolete(&self, seg: u64) -> bool {
        self.closed
            || self.segment.is_some_and(|s| s > seg)
            || self.broken_through.is_some_and(|s| s >= seg)
    }
    fn staged_bytes(&self) -> usize {
        self.staged_candidate
            .as_ref()
            .map_or(0, |s| s.frames.iter().map(EncodedAccessUnit::byte_len).sum())
    }
    fn staged_frames(&self) -> usize {
        self.staged_candidate
            .as_ref()
            .map_or(0, |s| s.frames.len())
    }
    fn frame_cap(&self) -> usize {
        if self.starting_decoder {
            self.steady_frames.max(8)
        } else {
            self.steady_frames
        }
    }
    fn fits(&self, len: usize) -> bool {
        self.fits_for(len, false)
    }
    fn fits_for(&self, len: usize, fec: bool) -> bool {
        let queued: usize = self.queue.iter().map(EncodedAccessUnit::byte_len).sum();
        let used_frames = self.reading
            + self.queue.len()
            + self.staged_frames()
            + usize::from(self.delivering.is_some());
        let cap = self.frame_cap();
        let frame_ok = if fec {
            // RD-007: fec = true 推测入队须至少预留 1 槽余量，不抢占活跃可靠流
            used_frames + 1 < cap
        } else {
            used_frames < cap
        };
        frame_ok
            && self.reading_bytes
                + queued
                + self.staged_bytes()
                + self.delivering.unwrap_or_default()
                + len
                <= QUEUE_BYTES
    }
}

impl Subscriptions {
    #[cfg(test)]
    pub fn bind(
        &self,
        epoch: u64,
        geometry: u64,
        profile: &NegotiatedVideoProfile,
    ) -> crate::Result<()> {
        self.bind_with_allowed(epoch, geometry, profile, vec![profile.codec])
    }

    pub fn bind_with_allowed(
        &self,
        epoch: u64,
        geometry: u64,
        profile: &NegotiatedVideoProfile,
        mut allowed_codecs: Vec<VideoCodec>,
    ) -> crate::Result<()> {
        if !allowed_codecs.contains(&profile.codec) {
            allowed_codecs.push(profile.codec);
        }
        let mut lanes = self.lanes.lock().unwrap();
        if let Some(l) = lanes.get(&epoch) {
            if l.state.lock().unwrap().active_codec == profile.codec {
                return Ok(());
            }
            return Err(crate::NnError::Protocol("订阅标识重复且编码不同".into()));
        }
        if lanes.len() >= MAX_WINDOWS {
            return Err(crate::NnError::Protocol("订阅数超限".into()));
        }
        lanes.insert(
            epoch,
            Arc::new(ReceiveLane {
                epoch,
                profile: profile.clone(),
                allowed_codecs,
                state: Mutex::new(Pending {
                    next_request: Some(Instant::now() + Duration::from_millis(350)),
                    geometry,
                    fps: profile.max_fps,
                    steady_frames: steady_queue_frames(profile.max_fps),
                    active_codec: profile.codec,
                    active_color_space: profile.color_space,
                    sdr_white_nits: clamp_sdr_white_nits(profile.sdr_white_nits),
                    max_luminance_nits: profile.max_luminance_nits,
                    active_config_gen: 0,
                    autonomous_hdr_allowed: profile.color_space == VideoColorSpace::Hdr10PqBt2020,
                    ..Default::default()
                }),
                credit: Notify::new(),
                delivery: Mutex::new(()),
                changed: watch::channel(()).0,
                wake: self.wake.clone(),
                fec: Mutex::new(FecFrameReassembler::new(4)),
            }),
        );
        self.wake.notify_one();
        Ok(())
    }

    pub fn unbind(&self, epoch: u64) {
        let old = self.lanes.lock().unwrap().remove(&epoch);
        if let Some(lane) = old {
            lane.close();
        }
    }

    pub fn clear(&self) {
        let old = std::mem::take(&mut *self.lanes.lock().unwrap());
        for lane in old.into_values() {
            lane.close();
        }
    }

    fn get(&self, epoch: u64) -> Option<Arc<ReceiveLane>> {
        self.lanes.lock().unwrap().get(&epoch).cloned()
    }

    pub fn status(&self, epoch: u64) -> Option<(u32, u64, Option<u64>)> {
        let lane = self.get(epoch)?;
        let p = lane.state.lock().unwrap();
        Some((p.fps, p.geometry, p.broken_through))
    }

    pub fn color_snapshot(&self, epoch: u64) -> Option<LaneColorSnapshot> {
        let lane = self.get(epoch)?;
        let p = lane.state.lock().unwrap();
        Some(LaneColorSnapshot {
            codec: p.active_codec,
            color_space: p.active_color_space,
            sdr_white_nits: p.sdr_white_nits,
            max_luminance_nits: p.max_luminance_nits,
            codec_config_gen: p.active_config_gen,
        })
    }

    pub fn begin_manual_preferences(&self, expected_codecs: &[VideoCodec]) {
        for l in self.lanes.lock().unwrap().values() {
            let filtered: Vec<VideoCodec> = expected_codecs
                .iter()
                .copied()
                .filter(|c| l.allowed_codecs.contains(c))
                .collect();
            let mut p = l.state.lock().unwrap();
            p.pending_manual_codecs = Some(filtered);
            p.staged_candidate = None;
        }
    }

    pub fn set_sink(&self, sink: Sink) {
        *self.sink.lock().unwrap() = Some(sink);
    }

    pub fn finish_manual_preferences(
        &self,
        accepted: bool,
        prefer_hdr: bool,
        applied_fps: u32,
        targets: &[AppliedTargetProfile],
    ) {
        let sink = self.sink.lock().unwrap().clone();
        let lanes: Vec<Arc<ReceiveLane>> = self.lanes.lock().unwrap().values().cloned().collect();
        for l in lanes {
            let mut p = l.state.lock().unwrap();
            p.pending_manual_codecs = None;
            if accepted {
                p.autonomous_hdr_allowed = prefer_hdr;
                if let Some(t) = targets.iter().find(|t| t.window_epoch == l.epoch) {
                    if t.codec_config_gen >= p.active_config_gen
                        && l.allowed_codecs.contains(&t.profile.codec)
                    {
                        p.fps = t.profile.max_fps;
                        p.steady_frames = steady_queue_frames(t.profile.max_fps);
                        p.active_codec = t.profile.codec;
                        p.active_color_space = t.profile.color_space;
                        if t.profile.sdr_white_nits > 0 {
                            p.sdr_white_nits = clamp_sdr_white_nits(t.profile.sdr_white_nits);
                        }
                        p.max_luminance_nits = t.profile.max_luminance_nits;
                        p.active_config_gen = t.codec_config_gen;
                    }
                } else if applied_fps > 0 {
                    p.fps = applied_fps;
                    p.steady_frames = steady_queue_frames(applied_fps);
                }
                if let Some(mut staged) = p.staged_candidate.take() {
                    if staged.codec == p.active_codec
                        && staged.codec_config_gen >= p.active_config_gen
                        && !p.obsolete(staged.segment_id)
                    {
                        p.queue.clear();
                        p.segment = Some(staged.segment_id);
                        p.active_config_gen = staged.codec_config_gen;
                        p.starting_decoder = true;
                        p.next_request = None;
                        p.attempts = 0;
                        while let Some(au) = staged.frames.pop_front() {
                            if p.hub.accept_for_decode(&au) {
                                p.geometry = au.geometry_epoch;
                                p.queue.push_back(au);
                            }
                        }
                        l.changed.send_replace(());
                        l.wake.notify_one();
                        if !p.draining && !p.queue.is_empty() {
                            if let Some(s) = sink.as_ref() {
                                p.draining = true;
                                let lane_c = l.clone();
                                let sink_c = s.clone();
                                tokio::task::spawn_blocking(move || lane_c.drain(&sink_c));
                            }
                        }
                    } else {
                        l.credit.notify_one();
                    }
                }
            } else if p.staged_candidate.take().is_some() {
                l.credit.notify_one();
            }
        }
    }

    pub fn apply_color_state(
        &self,
        epoch: u64,
        codec_config_gen: u32,
        color_space: VideoColorSpace,
        max_luminance_nits: u16,
        sdr_white_nits: u16,
    ) {
        let Some(lane) = self.get(epoch) else {
            return;
        };
        let mut p = lane.state.lock().unwrap();
        if p.closed || codec_config_gen < p.active_config_gen {
            return;
        }
        p.active_color_space = color_space;
        p.max_luminance_nits = max_luminance_nits;
        p.sdr_white_nits = clamp_sdr_white_nits(sdr_white_nits);
    }

    fn next_due(&self) -> Option<(Instant, Arc<ReceiveLane>)> {
        self.lanes
            .lock()
            .unwrap()
            .values()
            .filter_map(|l| {
                let at = l.state.lock().unwrap().next_request?;
                Some((at, l.clone()))
            })
            .min_by_key(|x| x.0)
    }
}

/// Account for partial reliable reads even if the future is cancelled mid-frame.
struct Reservation(Arc<ReceiveLane>, usize);
impl Drop for Reservation {
    fn drop(&mut self) {
        if self.1 == 0 {
            return;
        }
        let mut p = self.0.state.lock().unwrap();
        p.reading -= 1;
        p.reading_bytes -= self.1;
        self.0.credit.notify_one();
    }
}

impl ReceiveLane {
    fn close(&self) {
        {
            let mut p = self.state.lock().unwrap();
            p.closed = true;
            p.next_request = None;
            p.queue.clear();
        }
        self.changed.send_replace(());
        self.wake.notify_one();
        // An unbind is a barrier for synchronous platform callbacks.
        drop(self.delivery.lock().unwrap());
    }

    fn broken(&self, p: &mut Pending, seg: u64) {
        if p.obsolete(seg) {
            return;
        }
        p.broken_through = Some(seg);
        p.queue.clear();
        if p.attempts < 3 {
            p.next_request.get_or_insert_with(Instant::now);
        }
        self.changed.send_replace(());
        self.wake.notify_one();
    }

    fn fail(&self, seg: u64) {
        self.broken(&mut self.state.lock().unwrap(), seg);
    }

    fn reserve(self: &Arc<Self>, seg: u64, kind: FrameKind, len: usize) -> Option<Reservation> {
        let mut p = self.state.lock().unwrap();
        if p.obsolete(seg) {
            return None;
        }
        if kind == FrameKind::IdrWithConfig && p.segment.is_none_or(|s| seg > s) {
            p.queue.clear();
        }
        if len == 0 || len > crate::proto::MAX_VIDEO_FRAME_BYTES || !p.fits(len) {
            self.broken(&mut p, seg);
            return None;
        }
        p.reading += 1;
        p.reading_bytes += len;
        Some(Reservation(self.clone(), len))
    }

    fn offer(
        self: &Arc<Self>,
        au: EncodedAccessUnit,
        fec: bool,
        reservation: Option<Reservation>,
        sink: &Sink,
    ) {
        let mut p = self.state.lock().unwrap();
        let seg = au.segment_id;
        if p.obsolete(seg) || p.hub.duplicate(&au) {
            return;
        }
        let basic_invalid = au.window_epoch != self.epoch
            || !self.allowed_codecs.contains(&au.codec)
            || au.payload.is_empty()
            || au.visible_width == 0
            || au.visible_height == 0
            || au.visible_width > au.coded_width
            || au.visible_height > au.coded_height
            || u32::from(au.visible_width) > self.profile.max_width
            || u32::from(au.visible_height) > self.profile.max_height
            || au.geometry_epoch < p.geometry;
        if basic_invalid {
            if !fec {
                self.broken(&mut p, seg);
            }
            return;
        }

        // 若该帧属于已暂存的未决手动热切候选段，继续有界追加到候选队列等待 Ack
        if !fec {
            let append_staged = p.staged_candidate.as_ref().is_some_and(|staged| {
                staged.segment_id == seg
                    && staged.codec == au.codec
                    && staged.codec_config_gen == au.codec_config_gen
                    && au.kind != FrameKind::IdrWithConfig
            });
            if append_staged {
                if let Some(mut ticket) = reservation {
                    p.reading -= 1;
                    p.reading_bytes -= ticket.1;
                    ticket.1 = 0;
                }
                if let Some(staged) = p.staged_candidate.as_mut() {
                    staged.frames.push_back(au);
                }
                return;
            }
        }

        let is_new_segment = p.segment.is_none_or(|cur| seg > cur);
        if au.codec != p.active_codec {
            let valid_cross_seg_switch = is_new_segment
                && au.kind == FrameKind::IdrWithConfig
                && au.codec_config_gen > p.active_config_gen;
            if !valid_cross_seg_switch {
                if !fec {
                    self.broken(&mut p, seg);
                }
                return;
            }
            // 判断该跨编码切换是否属于尚未收到 Ack 的未决手动偏好请求候选
            let is_pending_manual = p
                .pending_manual_codecs
                .as_ref()
                .is_some_and(|cands| cands.contains(&au.codec));
            if is_pending_manual && !fec {
                if let Some(mut ticket) = reservation {
                    p.reading -= 1;
                    p.reading_bytes -= ticket.1;
                    ticket.1 = 0;
                }
                let mut frames = VecDeque::new();
                frames.push_back(au.clone());
                p.staged_candidate = Some(StagedCandidate {
                    segment_id: seg,
                    codec: au.codec,
                    codec_config_gen: au.codec_config_gen,
                    frames,
                });
                return;
            }
            // 否则：允许 Host 自主降级或已获准 HDR 动态切换立即原子切换编码
            if fec {
                return;
            }
            p.active_codec = au.codec;
            p.active_config_gen = au.codec_config_gen;
            p.staged_candidate = None;
            // 降回 8-bit 编码时色彩同步回落 SDR
            if !au.codec.is_10bit() {
                p.active_color_space = VideoColorSpace::SdrBt709;
            }
            // 清空旧 FEC 重组状态
            *self.fec.lock().unwrap() = FecFrameReassembler::new(4);
        }

        if fec {
            // FEC is only a speculative fast path. Under pressure prefer the reliable copy.
            if !p.fits_for(au.byte_len(), true) || !p.hub.accept_fec_recovered(&au) {
                return;
            }
        } else if !p.hub.accept_for_decode(&au) {
            self.broken(&mut p, seg);
            return;
        }
        if let Some(mut ticket) = reservation {
            p.reading -= 1;
            p.reading_bytes -= ticket.1;
            ticket.1 = 0;
        }
        if au.kind == FrameKind::IdrWithConfig {
            p.queue.clear();
            p.segment = Some(seg);
            p.active_config_gen = p.active_config_gen.max(au.codec_config_gen);
            p.starting_decoder = true;
            p.geometry = au.geometry_epoch;
            p.next_request = None;
            p.attempts = 0;
            self.changed.send_replace(());
            self.wake.notify_one();
        }
        if fec {
            nn_video_trace::record(
                nn_video_trace::Stage::Fec,
                au.window_epoch,
                seg,
                au.frame_seq,
                au.pts_us,
                au.byte_len() as u64,
            );
        }
        nn_video_trace::record(
            nn_video_trace::Stage::Received,
            au.window_epoch,
            seg,
            au.frame_seq,
            au.pts_us,
            au.byte_len() as u64,
        );
        p.queue.push_back(au);
        if p.draining {
            return;
        }
        p.draining = true;
        let lane = self.clone();
        let sink = sink.clone();
        tokio::task::spawn_blocking(move || lane.drain(&sink));
    }

    fn drain(&self, sink: &Sink) {
        loop {
            let serial = self.delivery.lock().unwrap();
            let au = {
                let mut p = self.state.lock().unwrap();
                let Some(au) = p.queue.pop_front() else {
                    p.draining = false;
                    return;
                };
                p.delivering = Some(au.byte_len());
                au
            };
            let ok = sink(&au);
            let mut p = self.state.lock().unwrap();
            if p.segment == Some(au.segment_id) {
                p.starting_decoder = false;
            }
            p.delivering = None;
            self.credit.notify_one();
            if !ok {
                self.broken(&mut p, au.segment_id);
            }
            drop(p);
            drop(serial);
        }
    }
}

impl VideoReceiver {
    pub(crate) fn new(
        subscriptions: Subscriptions,
        sink: impl Fn(&EncodedAccessUnit) -> bool + Send + Sync + 'static,
    ) -> Self {
        let sink: Sink = Arc::new(sink);
        subscriptions.set_sink(sink.clone());
        Self {
            subscriptions,
            sink,
        }
    }

    /// The stream kind has already been consumed by the platform's control/audio demultiplexer.
    pub async fn receive_stream(&self, stream: &mut RecvStream) {
        let Ok(header) = read_video_segment_header(stream).await else {
            return;
        };
        let Some(lane) = self.subscriptions.get(header.window_epoch) else {
            let _ = stream.stop(VIDEO_RESET_STALE_SEGMENT.into());
            return;
        };
        let seg = header.segment_id;
        let mut changed = lane.changed.subscribe();
        let mut received = false;
        loop {
            changed.borrow_and_update();
            if lane.state.lock().unwrap().obsolete(seg) {
                break;
            }
            // Do not cancel a partially read header when FEC opens this very same segment.
            let obsolete = async {
                while changed.changed().await.is_ok() {
                    if lane.state.lock().unwrap().obsolete(seg) {
                        break;
                    }
                }
            };
            let read = async {
                // Apply bounded flow control before consuming another reliable header.
                // A short decoder startup burst need not break an otherwise healthy GOP.
                // Opening a fresh hardware decoder can exceed one frame period.
                // This is a read-credit wait only. Never enlarge the sender deadline or byte budget.
                let wait = if lane.state.lock().unwrap().starting_decoder {
                    350
                } else {
                    25
                };
                tokio::time::timeout(Duration::from_millis(wait), async {
                    loop {
                        let ready = lane.credit.notified();
                        let ready_for_header = {
                            let p = lane.state.lock().unwrap();
                            // A new stream can carry the IDR that replaces the whole backlog.
                            p.fits(1) || p.segment.is_some_and(|current| seg > current)
                        };
                        if ready_for_header {
                            break;
                        }
                        ready.await;
                    }
                })
                .await
                .map_err(|_| crate::NnError::Transport("解码队列阻塞".into()))?;
                let Some(h) = read_video_frame_header(stream).await? else {
                    return Ok::<_, crate::NnError>(None);
                };
                let reservation = lane
                    .reserve(seg, h.kind, h.payload_len as usize)
                    .ok_or_else(|| crate::NnError::Protocol("视频输入超限或已失效".into()))?;
                let au = read_video_payload(stream, &header, h).await?;
                Ok(Some((au, reservation)))
            };
            tokio::select! {
                _=obsolete=>break,
                result=read=>match result {
                    Ok(Some((au,ticket)))=> {
                        received=true;
                        lane.offer(au,false,Some(ticket),&self.sink);
                    }
                    Ok(None) if received=>return, // Normal FIN is not a loss.
                    _=>{lane.fail(seg);break;}
                }
            }
        }
        let _ = stream.stop(VIDEO_RESET_STALE_SEGMENT.into());
    }

    fn datagram(&self, raw: &[u8]) {
        let Ok(h) = FecShardHeader::decode(raw) else {
            return;
        };
        if h.orig_len as usize > MAX_FEC_FRAME_BYTES || raw.len() > 2048 {
            return;
        }
        let Some(lane) = self.subscriptions.get(h.window_epoch) else {
            return;
        };
        if lane.state.lock().unwrap().obsolete(h.segment_id) {
            return;
        }
        let frame = lane.fec.lock().unwrap().push_datagram_au(raw);
        if let Ok(Some(au)) = frame {
            lane.offer(au, true, None, &self.sink);
        }
    }

    /// One timer per connection; no periodic work for a healthy, idle picture.
    pub async fn run(&self, conn: Connection, session: Weak<AsyncMutex<ControllerSession>>) {
        loop {
            let due = self.subscriptions.next_due();
            tokio::select! {
                biased;
                _=conn.closed()=>break,
                _=self.subscriptions.wake.notified()=>{},
                _=async {
                    match &due {
                        Some((t,_))=>tokio::time::sleep_until((*t).into()).await,
                        None=>std::future::pending().await,
                    }
                }=>{
                    let Some((_,lane))=due else {continue;};
                    let Some(session)=session.upgrade() else {break;};
                    let mut session=session.lock().await;
                    let send={
                        let mut p=lane.state.lock().unwrap();
                        if p.closed || p.next_request.is_none_or(|at| at > Instant::now()) {false}
                        else {
                            p.attempts+=1;
                            p.next_request=(p.attempts<3).then(||Instant::now()+Duration::from_millis(900));
                            true
                        }
                    };
                    if send && session.request_keyframe(lane.epoch,false).await.is_err() {break;}
                }
                data=conn.read_datagram()=>match data {Ok(bytes)=>self.datagram(&bytes),Err(_)=>break}
            }
        }
        self.subscriptions.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VideoCodec;
    use bytes::Bytes;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn subscription() -> (Subscriptions, Arc<ReceiveLane>) {
        let subs = Subscriptions::default();
        subs.bind(
            4,
            1,
            &NegotiatedVideoProfile {
                codec: VideoCodec::H264_8Bit,
                max_width: 1920,
                max_height: 1080,
                max_fps: 60,
                color_space: VideoColorSpace::SdrBt709,
                sdr_white_nits: 0,
                max_luminance_nits: 0,
            },
        )
        .unwrap();
        let lane = subs.get(4).unwrap();
        (subs, lane)
    }

    fn unit(segment_id: u64, frame_seq: u64, kind: FrameKind) -> EncodedAccessUnit {
        EncodedAccessUnit {
            window_epoch: 4,
            geometry_epoch: 1,
            codec_config_gen: 1,
            segment_id,
            frame_seq,
            pts_us: frame_seq * 1000,
            codec: VideoCodec::H264_8Bit,
            kind,
            coded_width: 1920,
            coded_height: 1088,
            visible_width: 1920,
            visible_height: 1080,
            payload: Bytes::from_static(b"frame"),
        }
    }

    fn reliable(lane: &Arc<ReceiveLane>, au: EncodedAccessUnit, sink: &Sink) {
        let ticket = lane.reserve(au.segment_id, au.kind, au.byte_len()).unwrap();
        lane.offer(au, false, Some(ticket), sink);
    }

    #[tokio::test]
    async fn repaired_and_reliable_inputs_have_one_serial_decoder_and_one_delivery() {
        let (_subs, lane) = subscription();
        let (entered, mut output) = tokio::sync::mpsc::unbounded_channel();
        let (tx, rx) = std::sync::mpsc::channel();
        let resume = Mutex::new(rx);
        let inside = AtomicBool::new(false);
        let sink: Sink = Arc::new(move |frame| {
            assert!(!inside.swap(true, Ordering::SeqCst));
            entered.send((frame.segment_id, frame.frame_seq)).unwrap();
            if frame.segment_id == 1 {
                resume
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
            }
            inside.store(false, Ordering::SeqCst);
            true
        });
        reliable(&lane, unit(1, 1, FrameKind::IdrWithConfig), &sink);
        assert_eq!(output.recv().await, Some((1, 1)));
        lane.offer(unit(1, 3, FrameKind::Predicted), true, None, &sink);
        lane.offer(unit(1, 2, FrameKind::Predicted), true, None, &sink);
        reliable(&lane, unit(1, 2, FrameKind::Predicted), &sink);
        assert_eq!(lane.state.lock().unwrap().queue.len(), 1);
        reliable(&lane, unit(2, 4, FrameKind::IdrWithConfig), &sink);
        lane.offer(unit(1, 3, FrameKind::Predicted), true, None, &sink);
        lane.fail(1);
        lane.offer(unit(2, 6, FrameKind::Predicted), true, None, &sink);
        lane.offer(unit(2, 5, FrameKind::Predicted), true, None, &sink);
        reliable(&lane, unit(2, 5, FrameKind::Predicted), &sink);
        assert!(output.try_recv().is_err());
        tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            assert_eq!(output.recv().await, Some((2, 4)));
            assert_eq!(output.recv().await, Some((2, 5)));
        })
        .await
        .unwrap();
        lane.close();
        let p = lane.state.lock().unwrap();
        assert_eq!((p.reading, p.reading_bytes, p.broken_through), (0, 0, None));
        assert!(output.try_recv().is_err());
    }

    #[tokio::test]
    async fn reservations_count_partial_frames_and_cancelled_reads_return_credit() {
        let (subs, lane) = subscription();
        let idr = FrameKind::IdrWithConfig;
        let a = lane.reserve(1, idr, 8 * 1024 * 1024).unwrap();
        let b = lane
            .reserve(1, FrameKind::Predicted, 8 * 1024 * 1024)
            .unwrap();
        assert!(lane.reserve(1, FrameKind::Predicted, 1).is_none());
        assert_eq!(subs.status(4).unwrap().2, Some(1));
        drop((a, b));
        assert_eq!(lane.state.lock().unwrap().reading_bytes, 0);
        assert!(lane.reserve(1, idr, 10).is_none());
        let credits: Vec<_> = (0..QUEUE_FRAMES)
            .map(|_| lane.reserve(2, idr, 1).unwrap())
            .collect();
        assert!(lane.reserve(2, idr, 1).is_none());
        drop(credits);
        let old = lane.reserve(3, idr, 5).unwrap();
        subs.unbind(4);
        assert!(subs.status(4).is_none());
        let sink: Sink = Arc::new(|_| panic!("closed decoder"));
        lane.offer(unit(3, 1, idr), false, Some(old), &sink);
        assert_eq!(lane.state.lock().unwrap().reading_bytes, 0);
    }

    #[tokio::test]
    async fn reject_invalid_geometry_and_failed_decoder_without_losing_new_segment() {
        let (subs, lane) = subscription();
        let (sent, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let sink: Sink = Arc::new(move |au| {
            sent.send(au.segment_id).unwrap();
            au.segment_id != 2
        });
        let mut malformed = unit(1, 1, FrameKind::IdrWithConfig);
        malformed.visible_height = 1081;
        reliable(&lane, malformed, &sink);
        assert_eq!(subs.status(4).unwrap().2, Some(1));
        reliable(&lane, unit(2, 2, FrameKind::IdrWithConfig), &sink);
        tokio::time::timeout(Duration::from_secs(1), async {
            assert_eq!(seen.recv().await, Some(2));
            while subs.status(4).unwrap().2 != Some(2) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(lane.reserve(2, FrameKind::Predicted, 1).is_none());
        reliable(&lane, unit(3, 3, FrameKind::IdrWithConfig), &sink);
        lane.fail(2);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), seen.recv())
                .await
                .unwrap(),
            Some(3)
        );
        assert!(subs.next_due().is_none());
        subs.clear();
    }
}
