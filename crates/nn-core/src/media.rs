use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::{NnError, Result};
use crate::proto::{CodecCapabilities, StreamPreferences, MAX_VIDEO_FRAME_BYTES};

/// 过期/滞留视频分段流 `RESET_STREAM` 应用错误码。
pub const VIDEO_RESET_STALE_SEGMENT: u32 = 0x1001;
/// 硬件编码 NV12 像素对齐步长（防奇数宽高硬件编码报错）。
pub const CODED_DIM_ALIGNMENT: u16 = 16;
/// 段首 `IdrWithConfig` 写入及排空过渡期发送队列帧槽上限（仍受 `QUEUE_BYTES = 16 MiB` 硬约束，RD-007）。
pub const IDR_STARTUP_QUEUE_FRAMES: usize = 14;
/// 段首 `IdrWithConfig` 最小写截止时限（80 ms，RD-007）。
pub const IDR_WRITE_MIN_DEADLINE: Duration = Duration::from_millis(80);

/// 支持的视频编码格式（严格区分位深与色度抽样；线协议占用 1 字节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum VideoCodec {
    H264_8Bit = 1,
    Hevc8BitMain = 2,
    Hevc10BitMain10 = 3,
    Hevc8Bit444 = 4,
    Hevc10Bit444 = 5,
}

impl VideoCodec {
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            1 => Ok(Self::H264_8Bit),
            2 => Ok(Self::Hevc8BitMain),
            3 => Ok(Self::Hevc10BitMain10),
            4 => Ok(Self::Hevc8Bit444),
            5 => Ok(Self::Hevc10Bit444),
            other => Err(NnError::Protocol(format!("未知视频编码标识: {other}"))),
        }
    }

    pub fn is_hevc(self) -> bool {
        !matches!(self, Self::H264_8Bit)
    }

    pub fn is_10bit(self) -> bool {
        matches!(self, Self::Hevc10BitMain10 | Self::Hevc10Bit444)
    }

    pub fn is_444(self) -> bool {
        matches!(self, Self::Hevc8Bit444 | Self::Hevc10Bit444)
    }
}

/// 色彩空间与动态范围（权威来源：码流 SPS VUI；控制面仅补充参考白与状态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum VideoColorSpace {
    #[default]
    SdrBt709 = 0,
    Hdr10PqBt2020 = 1,
}

impl VideoColorSpace {
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            0 => Ok(Self::SdrBt709),
            1 => Ok(Self::Hdr10PqBt2020),
            other => Err(NnError::Protocol(format!("未知视频色彩空间标识: {other}"))),
        }
    }
}

/// 编码帧依赖语义：
/// 硬规则（v2 §3.4）：关闭 B 帧不意味着 P 帧可丢，依赖未知一律按 `Predicted`（不可盲丢）处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum FrameKind {
    /// 携带参数集（VPS/SPS/PPS）的随机接入 IDR 帧，可独立开启新闭合 GOP 分段。
    IdrWithConfig = 1,
    /// 预测帧或依赖未知帧：绝不可在发送侧盲目覆写/跳过，否则破坏解码器 DPB 参考链。
    Predicted = 2,
    /// 显式由硬件编码器标记为不被任何后续帧参考的时域分层帧（如 L1T2 T1）。
    NonReference = 3,
}

impl FrameKind {
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            1 => Ok(Self::IdrWithConfig),
            2 => Ok(Self::Predicted),
            3 => Ok(Self::NonReference),
            other => Err(NnError::Protocol(format!("未知帧类型标识: {other}"))),
        }
    }

    pub fn is_droppable_without_breaking_chain(self) -> bool {
        matches!(self, Self::NonReference)
    }
}

/// 按 16 像素向上对齐编码宽高，避免奇数像素尺寸触发硬件 YUV 4:2:0 (NV12) 编码失败。
pub fn align_coded_dimensions(visible_w: u16, visible_h: u16) -> Result<(u16, u16)> {
    if visible_w == 0 || visible_h == 0 {
        return Err(NnError::Protocol("视频可见尺寸不能为 0".into()));
    }
    let align = |v: u16| -> u16 {
        let rem = v % CODED_DIM_ALIGNMENT;
        if rem == 0 {
            v
        } else {
            v.saturating_add(CODED_DIM_ALIGNMENT - rem)
        }
    };
    Ok((align(visible_w), align(visible_h)))
}

/// 双端视频编解码与色彩能力协商：
/// - `H.264 8-bit` 为跨端强制互通底线，无交集明确报错绝不强推；
/// - `prefer_hdr` 与 `prefer_444` 默认关闭：仅当 `peer_minor >= 2`、偏好开启、Host 实际 HDR 激活且双端能力匹配时才协商高阶档；
/// - 按档位分别受 `max_fps_444` / `max_fps_hdr10` 交集钳制（RD-036）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NegotiatedVideoProfile {
    pub codec: VideoCodec,
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
    #[serde(default)]
    pub color_space: VideoColorSpace,
    /// 0 表示未上报（控制端按默认 203 nits 处理）；有效值钳制在 [80, 1000]
    #[serde(default)]
    pub sdr_white_nits: u16,
    #[serde(default)]
    pub max_luminance_nits: u16,
}

pub fn clamp_sdr_white_nits(nits: u16) -> u16 {
    if nits == 0 {
        203
    } else {
        nits.clamp(80, 1000)
    }
}

pub fn negotiate_video_profile(
    host: &CodecCapabilities,
    controller: &CodecCapabilities,
) -> Result<NegotiatedVideoProfile> {
    negotiate_video_profile_v2(
        host,
        controller,
        &StreamPreferences::default(),
        false,
        None,
        &[],
        0,
    )
}

pub fn negotiate_video_profile_v2(
    host: &CodecCapabilities,
    controller: &CodecCapabilities,
    prefs: &StreamPreferences,
    host_hdr_active: bool,
    preferred_codec: Option<VideoCodec>,
    excluded_codecs: &[VideoCodec],
    peer_minor: u16,
) -> Result<NegotiatedVideoProfile> {
    let mut h = host.clone();
    let mut c = controller.clone();

    // 1. 过滤订阅硬约束（如 WebRTC 强制 H264_8Bit 清零全部 HEVC/4:4:4 位）与排除集
    if preferred_codec == Some(VideoCodec::H264_8Bit) {
        h.hevc_8bit_main = false;
        h.hevc_10bit_main10 = false;
        h.hevc_8bit_444 = false;
        h.hevc_10bit_444 = false;
        h.hdr10_pq = false;
        c.hevc_8bit_main = false;
        c.hevc_10bit_main10 = false;
        c.hevc_8bit_444 = false;
        c.hevc_10bit_444 = false;
        c.hdr10_pq = false;
    }
    for &ex in excluded_codecs {
        match ex {
            VideoCodec::H264_8Bit => {
                h.h264_8bit = false;
                c.h264_8bit = false;
            }
            VideoCodec::Hevc8BitMain => {
                h.hevc_8bit_main = false;
                c.hevc_8bit_main = false;
            }
            VideoCodec::Hevc10BitMain10 => {
                h.hevc_10bit_main10 = false;
                c.hevc_10bit_main10 = false;
            }
            VideoCodec::Hevc8Bit444 => {
                h.hevc_8bit_444 = false;
                c.hevc_8bit_444 = false;
            }
            VideoCodec::Hevc10Bit444 => {
                h.hevc_10bit_444 = false;
                c.hevc_10bit_444 = false;
            }
        }
    }

    let max_width = h.max_width.min(c.max_width);
    let max_height = h.max_height.min(c.max_height);
    if max_width == 0 || max_height == 0 {
        return Err(NnError::Protocol("协商后的分辨率上限为 0".into()));
    }

    let tier_fps = |codec: VideoCodec, color: VideoColorSpace| -> u32 {
        h.effective_tier_fps(codec, color)
            .min(c.effective_tier_fps(codec, color))
    };

    let mut chosen: Option<(VideoCodec, VideoColorSpace, u32)> = None;

    // 2. HDR 路径（默认关闭；绝不在 prefer_hdr=false 或 host_hdr_active=false 时自动选 Main10）
    if peer_minor >= 2 && prefs.prefer_hdr && host_hdr_active && h.hdr10_pq && c.hdr10_pq {
        if prefs.prefer_444 && h.hevc_10bit_444 && c.hevc_10bit_444 {
            let fps = tier_fps(VideoCodec::Hevc10Bit444, VideoColorSpace::Hdr10PqBt2020);
            if fps > 0 {
                chosen = Some((VideoCodec::Hevc10Bit444, VideoColorSpace::Hdr10PqBt2020, fps));
            }
        }
        if chosen.is_none() && h.hevc_10bit_main10 && c.hevc_10bit_main10 {
            let fps = tier_fps(VideoCodec::Hevc10BitMain10, VideoColorSpace::Hdr10PqBt2020);
            if fps > 0 {
                chosen = Some((
                    VideoCodec::Hevc10BitMain10,
                    VideoColorSpace::Hdr10PqBt2020,
                    fps,
                ));
            }
        }
    }

    // 3. SDR 路径
    if chosen.is_none() && peer_minor >= 2 && prefs.prefer_444 && h.hevc_8bit_444 && c.hevc_8bit_444
    {
        let fps = tier_fps(VideoCodec::Hevc8Bit444, VideoColorSpace::SdrBt709);
        if fps > 0 {
            chosen = Some((VideoCodec::Hevc8Bit444, VideoColorSpace::SdrBt709, fps));
        }
    }
    if chosen.is_none() && h.hevc_8bit_main && c.hevc_8bit_main {
        let fps = tier_fps(VideoCodec::Hevc8BitMain, VideoColorSpace::SdrBt709);
        if fps > 0 {
            chosen = Some((VideoCodec::Hevc8BitMain, VideoColorSpace::SdrBt709, fps));
        }
    }
    if chosen.is_none() && h.h264_8bit && c.h264_8bit {
        let fps = tier_fps(VideoCodec::H264_8Bit, VideoColorSpace::SdrBt709);
        if fps > 0 {
            chosen = Some((VideoCodec::H264_8Bit, VideoColorSpace::SdrBt709, fps));
        }
    }

    let Some((codec, color_space, max_fps)) = chosen else {
        return Err(NnError::Protocol(
            "双端编解码能力无交集（均未满足可用编码底线）".into(),
        ));
    };

    Ok(NegotiatedVideoProfile {
        codec,
        max_width,
        max_height,
        max_fps,
        color_space,
        sdr_white_nits: 0,
        max_luminance_nits: 0,
    })
}

/// 编码前最新帧合并槽位（严格位于「采集输出 → 硬件编码器输入」之间）。
/// 当编码器忙时，新采集的原始帧直接覆写尚未进入编码器的旧原始帧，零参考链破坏代价。
#[derive(Debug)]
pub struct PreEncodeSlot<T> {
    pending: Option<T>,
    overwritten_count: u64,
    accepted_count: u64,
}

impl<T> Default for PreEncodeSlot<T> {
    fn default() -> Self {
        Self {
            pending: None,
            overwritten_count: 0,
            accepted_count: 0,
        }
    }
}

impl<T> PreEncodeSlot<T> {
    /// 采集回调提交最新原始帧；若槽位中已有未编码旧帧则安全覆写并计入统计。
    pub fn push_latest(&mut self, frame: T) -> Option<T> {
        self.accepted_count = self.accepted_count.saturating_add(1);
        let replaced = self.pending.replace(frame);
        if replaced.is_some() {
            self.overwritten_count = self.overwritten_count.saturating_add(1);
        }
        replaced
    }

    /// 硬件编码线程取出待编码的最新原始帧。
    pub fn take_next(&mut self) -> Option<T> {
        self.pending.take()
    }

    pub fn overwritten_count(&self) -> u64 {
        self.overwritten_count
    }

    pub fn accepted_count(&self) -> u64 {
        self.accepted_count
    }
}

/// 不可变引用计数压缩访问单元（跨异步任务零裸指针借用风险，可在兼容订阅者间零拷贝共享）。
#[derive(Debug, Clone)]
pub struct EncodedAccessUnit {
    pub window_epoch: u64,
    pub geometry_epoch: u64,
    pub codec_config_gen: u32,
    pub segment_id: u64,
    pub frame_seq: u64,
    pub pts_us: u64,
    pub codec: VideoCodec,
    pub kind: FrameKind,
    pub coded_width: u16,
    pub coded_height: u16,
    pub visible_width: u16,
    pub visible_height: u16,
    pub payload: Bytes,
}

impl EncodedAccessUnit {
    pub fn byte_len(&self) -> usize {
        self.payload.len()
    }
}

/// 冷却与降码率 IDR 控制器：杜绝拥塞期频繁插入 4K IDR 引发正反馈雪崩。
#[derive(Debug, Clone)]
pub struct IdrController {
    cooldown: Duration,
    last_idr_at: Option<Instant>,
    pending_request: bool,
    current_bitrate_bps: u32,
    min_bitrate_bps: u32,
    max_bitrate_bps: u32,
    idr_issued_count: u64,
}

impl IdrController {
    pub fn new(
        cooldown: Duration,
        initial_bitrate_bps: u32,
        min_bitrate_bps: u32,
        max_bitrate_bps: u32,
    ) -> Self {
        Self {
            cooldown,
            last_idr_at: None,
            pending_request: false,
            current_bitrate_bps: initial_bitrate_bps.clamp(min_bitrate_bps, max_bitrate_bps),
            min_bitrate_bps,
            max_bitrate_bps,
            idr_issued_count: 0,
        }
    }

    /// 登记一次 IDR 恢复请求（多订阅者短时间内请求会自动合并），若因拥塞触发则先下调码率。
    pub fn request_recovery(&mut self, due_to_congestion: bool) {
        self.pending_request = true;
        if due_to_congestion {
            // 先下调码率至 65%，再受冷却窗口限频发 IDR，避免雪崩
            let reduced = ((self.current_bitrate_bps as u64) * 65 / 100) as u32;
            self.current_bitrate_bps = reduced.max(self.min_bitrate_bps);
        }
    }

    /// 网络恢复健康时温和爬升码率。
    pub fn notify_healthy_window(&mut self) {
        let bumped = ((self.current_bitrate_bps as u64) * 105 / 100) as u32;
        self.current_bitrate_bps = bumped.min(self.max_bitrate_bps);
    }

    /// 检查当前时刻是否允许发出下一次 IDR；若允许则消费合并请求并更新冷却时间戳。
    pub fn poll_should_emit_idr(&mut self, now: Instant) -> bool {
        if !self.pending_request {
            return false;
        }
        if let Some(last) = self.last_idr_at {
            if now.saturating_duration_since(last) < self.cooldown {
                return false;
            }
        }
        self.pending_request = false;
        self.last_idr_at = Some(now);
        self.idr_issued_count = self.idr_issued_count.saturating_add(1);
        true
    }

    pub(crate) fn cancel_pending(&mut self) {
        self.pending_request = false;
    }

    pub(crate) fn pending_deadline(&self, now: Instant) -> Option<Instant> {
        self.pending_request.then(|| {
            self.last_idr_at
                .map(|last| last + self.cooldown)
                .unwrap_or(now)
        })
    }

    pub fn current_bitrate_bps(&self) -> u32 {
        self.current_bitrate_bps
    }

    pub fn idr_issued_count(&self) -> u64 {
        self.idr_issued_count
    }
}

/// 单个订阅者的每窗口视频队列决策结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueDecision {
    /// 正常入队（待发送）。
    Enqueued,
    /// 跳过显式可丢弃的非参考帧（不破坏参考链）。
    DroppedNonReference,
    /// 因队列超限或已断链而停止转发依赖帧，须等待新闭合 GOP 的 IDR（并触发限频恢复）。
    PausedAwaitingIdr,
    /// 收到新的 `IdrWithConfig`，清空过时积压并切换到新闭合 GOP 分段。
    RecoveredWithNewIdr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartupPhase {
    Steady,
    IdrWriting {
        segment_id: u64,
        idr_deadline: Instant,
    },
    StartupDraining {
        segment_id: u64,
        drain_deadline: Instant,
        prev_write_done: Instant,
    },
}

#[derive(Debug, Clone)]
struct QueueEntry {
    au: Arc<EncodedAccessUnit>,
    enqueued_at: Instant,
    deadline: Instant,
    startup_protected: bool,
}

#[derive(Debug, Clone, Copy)]
struct ActiveWrite {
    bytes: usize,
    is_idr: bool,
    segment_id: u64,
}

/// 单订阅者单窗口视频发送队列（有界内存 + 参考链完整性保护 + HoL 熔断判定 + RD-007 两阶段段首启动保护）。
#[derive(Debug)]
pub struct SubscriberVideoQueue {
    max_queue_bytes: usize,
    max_queue_frames: usize,
    queue: VecDeque<QueueEntry>,
    writing: Option<ActiveWrite>,
    startup: StartupPhase,
    queued_bytes: usize,
    awaiting_idr: bool,
    active_segment_id: u64,
    dropped_non_ref: u64,
    dropped_dependent_while_broken: u64,
    chain_breaks: u64,
    peak_queued_bytes: usize,
}

impl SubscriberVideoQueue {
    pub fn new(max_queue_bytes: usize, max_queue_frames: usize) -> Self {
        Self {
            max_queue_bytes: max_queue_bytes.max(1),
            max_queue_frames: max_queue_frames.max(1),
            queue: VecDeque::new(),
            writing: None,
            startup: StartupPhase::Steady,
            queued_bytes: 0,
            awaiting_idr: true, // 新订阅者首帧必须从 IdrWithConfig 开始
            active_segment_id: 0,
            dropped_non_ref: 0,
            dropped_dependent_while_broken: 0,
            chain_breaks: 0,
            peak_queued_bytes: 0,
        }
    }

    /// 动态更新稳态帧槽上限（<= 60 Hz: 4；> 60 Hz: 6）。
    pub fn set_steady_frames(&mut self, max_queue_frames: usize) {
        self.max_queue_frames = max_queue_frames.max(1);
    }

    pub fn steady_frames(&self) -> usize {
        self.max_queue_frames
    }

    /// 处于段首 IDR 写入或有界排空过渡期时返回 true（供独占目标前端背压合并联动）。
    pub fn is_in_startup_phase(&self) -> bool {
        !matches!(self.startup, StartupPhase::Steady)
    }

    /// 计算流内队头阻塞（HoL）熔断阈值：`max(25ms, 1.5 * srtt)`。
    pub fn hol_threshold(srtt: Duration) -> Duration {
        let scaled = Duration::from_secs_f64(srtt.as_secs_f64() * 1.5);
        scaled.max(Duration::from_millis(25))
    }

    /// 当外部检测到当前发送流滞留超过 HoL 阈值或发送出错时，显式断链等待新 IDR。
    pub fn mark_chain_broken(&mut self) {
        self.clear_queue();
        self.startup = StartupPhase::Steady;
        if !self.awaiting_idr {
            self.chain_breaks = self.chain_breaks.saturating_add(1);
        }
        self.awaiting_idr = true;
    }

    /// 按参考链不变量将编码单元入队（传统显式固定 deadline 接口，保持原语义与单测兼容）：
    pub fn push(&mut self, au: Arc<EncodedAccessUnit>, now: Instant) -> EnqueueDecision {
        self.push_until(au, now, now + Duration::from_millis(25))
    }

    pub(crate) fn push_until(
        &mut self,
        au: Arc<EncodedAccessUnit>,
        now: Instant,
        deadline: Instant,
    ) -> EnqueueDecision {
        let sz = au.byte_len();
        let inflight = self.writing.map_or(0, |w| w.bytes);
        if sz == 0
            || sz > MAX_VIDEO_FRAME_BYTES
            || sz.saturating_add(inflight) > self.max_queue_bytes
            || usize::from(self.writing.is_some()) >= self.max_queue_frames
        {
            if au.kind == FrameKind::NonReference && !self.awaiting_idr {
                self.dropped_non_ref += 1;
                return EnqueueDecision::DroppedNonReference;
            }
            self.mark_chain_broken();
            return EnqueueDecision::PausedAwaitingIdr;
        }
        if au.kind == FrameKind::IdrWithConfig {
            self.clear_queue();
            self.startup = StartupPhase::Steady;
            self.awaiting_idr = false;
            self.active_segment_id = au.segment_id;
            self.queue.push_back(QueueEntry {
                au,
                enqueued_at: now,
                deadline,
                startup_protected: false,
            });
            self.queued_bytes = sz;
            self.peak_queued_bytes = self.peak_queued_bytes.max(self.queued_bytes + inflight);
            return EnqueueDecision::RecoveredWithNewIdr;
        }

        if self.awaiting_idr {
            self.dropped_dependent_while_broken =
                self.dropped_dependent_while_broken.saturating_add(1);
            return EnqueueDecision::PausedAwaitingIdr;
        }

        if au.segment_id != self.active_segment_id {
            self.mark_chain_broken();
            return EnqueueDecision::PausedAwaitingIdr;
        }
        let would_overflow = self.queue.len() + usize::from(self.writing.is_some())
            >= self.max_queue_frames
            || self
                .queued_bytes
                .saturating_add(sz)
                .saturating_add(inflight)
                > self.max_queue_bytes;
        if would_overflow {
            if au.kind.is_droppable_without_breaking_chain() {
                self.dropped_non_ref = self.dropped_non_ref.saturating_add(1);
                return EnqueueDecision::DroppedNonReference;
            }
            self.mark_chain_broken();
            self.dropped_dependent_while_broken =
                self.dropped_dependent_while_broken.saturating_add(1);
            return EnqueueDecision::PausedAwaitingIdr;
        }

        self.queue.push_back(QueueEntry {
            au,
            enqueued_at: now,
            deadline,
            startup_protected: false,
        });
        self.queued_bytes = self.queued_bytes.saturating_add(sz);
        self.peak_queued_bytes = self.peak_queued_bytes.max(self.queued_bytes + inflight);
        EnqueueDecision::Enqueued
    }

    /// 生产发送入队接口：实现 RD-007 两阶段段首启动保护（`IdrWriting -> StartupDraining -> Steady`）。
    pub fn push_with_srtt(
        &mut self,
        au: Arc<EncodedAccessUnit>,
        now: Instant,
        srtt: Duration,
    ) -> EnqueueDecision {
        let hol = Self::hol_threshold(srtt);
        let sz = au.byte_len();
        let inflight = self.writing.map_or(0, |w| w.bytes);
        if sz == 0
            || sz > MAX_VIDEO_FRAME_BYTES
            || sz.saturating_add(inflight) > self.max_queue_bytes
        {
            if au.kind == FrameKind::NonReference && !self.awaiting_idr {
                self.dropped_non_ref += 1;
                return EnqueueDecision::DroppedNonReference;
            }
            self.mark_chain_broken();
            return EnqueueDecision::PausedAwaitingIdr;
        }

        if au.kind == FrameKind::IdrWithConfig {
            let startup_cap = self.max_queue_frames.max(IDR_STARTUP_QUEUE_FRAMES);
            if usize::from(self.writing.is_some()) >= startup_cap {
                self.mark_chain_broken();
                return EnqueueDecision::PausedAwaitingIdr;
            }
            self.clear_queue();
            let idr_deadline = now + hol.max(IDR_WRITE_MIN_DEADLINE);
            self.awaiting_idr = false;
            self.active_segment_id = au.segment_id;
            self.startup = StartupPhase::IdrWriting {
                segment_id: au.segment_id,
                idr_deadline,
            };
            self.queue.push_back(QueueEntry {
                au,
                enqueued_at: now,
                deadline: idr_deadline,
                startup_protected: true,
            });
            self.queued_bytes = sz;
            self.peak_queued_bytes = self.peak_queued_bytes.max(self.queued_bytes + inflight);
            return EnqueueDecision::RecoveredWithNewIdr;
        }

        if self.awaiting_idr {
            self.dropped_dependent_while_broken =
                self.dropped_dependent_while_broken.saturating_add(1);
            return EnqueueDecision::PausedAwaitingIdr;
        }
        if au.segment_id != self.active_segment_id {
            self.mark_chain_broken();
            return EnqueueDecision::PausedAwaitingIdr;
        }

        let (frame_cap, deadline, protected) = match self.startup {
            StartupPhase::IdrWriting {
                segment_id,
                idr_deadline,
            } if segment_id == au.segment_id => (
                self.max_queue_frames.max(IDR_STARTUP_QUEUE_FRAMES),
                idr_deadline + hol,
                true,
            ),
            StartupPhase::StartupDraining {
                segment_id,
                drain_deadline,
                ..
            } if segment_id == au.segment_id => {
                if now >= drain_deadline {
                    self.mark_chain_broken();
                    self.dropped_dependent_while_broken =
                        self.dropped_dependent_while_broken.saturating_add(1);
                    return EnqueueDecision::PausedAwaitingIdr;
                }
                (
                    self.max_queue_frames.max(IDR_STARTUP_QUEUE_FRAMES),
                    drain_deadline,
                    true,
                )
            }
            _ => (self.max_queue_frames, now + hol, false),
        };

        let occupied = self.queue.len() + usize::from(self.writing.is_some());
        let would_overflow = occupied >= frame_cap
            || self
                .queued_bytes
                .saturating_add(sz)
                .saturating_add(inflight)
                > self.max_queue_bytes;
        if would_overflow {
            if au.kind.is_droppable_without_breaking_chain() {
                self.dropped_non_ref = self.dropped_non_ref.saturating_add(1);
                return EnqueueDecision::DroppedNonReference;
            }
            self.mark_chain_broken();
            self.dropped_dependent_while_broken =
                self.dropped_dependent_while_broken.saturating_add(1);
            return EnqueueDecision::PausedAwaitingIdr;
        }

        self.queue.push_back(QueueEntry {
            au,
            enqueued_at: now,
            deadline,
            startup_protected: protected,
        });
        self.queued_bytes = self.queued_bytes.saturating_add(sz);
        self.peak_queued_bytes = self.peak_queued_bytes.max(self.queued_bytes + inflight);
        EnqueueDecision::Enqueued
    }

    pub fn pop_next(&mut self) -> Option<(Arc<EncodedAccessUnit>, Instant)> {
        let item = self.queue.pop_front()?;
        self.queued_bytes = self.queued_bytes.saturating_sub(item.au.byte_len());
        Some((item.au, item.enqueued_at))
    }

    /// 唯一写任务取走帧后继续计入总预算，直到写完或确认取消。
    #[cfg(test)]
    pub(crate) fn begin_write(&mut self) -> Option<(Arc<EncodedAccessUnit>, Instant, Instant)> {
        self.begin_write_at(Instant::now(), Duration::ZERO)
    }

    pub(crate) fn begin_write_at(
        &mut self,
        _now: Instant,
        srtt: Duration,
    ) -> Option<(Arc<EncodedAccessUnit>, Instant, Instant)> {
        if self.writing.is_some() {
            return None;
        }
        let item = self.queue.pop_front()?;
        let bytes = item.au.byte_len();
        self.queued_bytes = self.queued_bytes.saturating_sub(bytes);
        let hol = Self::hol_threshold(srtt);
        let effective_deadline = if item.au.kind == FrameKind::IdrWithConfig {
            item.deadline
        } else {
            match self.startup {
                StartupPhase::StartupDraining {
                    segment_id,
                    drain_deadline,
                    prev_write_done,
                } if segment_id == item.au.segment_id && item.startup_protected => {
                    // 排空期每张标记参考帧在成为队头开始写出时的有效写截止：
                    // min(D, max(enqueued_at, prev_write_done) + hol)
                    let per_frame = item.enqueued_at.max(prev_write_done) + hol;
                    drain_deadline.min(per_frame)
                }
                _ => item.deadline,
            }
        };
        self.writing = Some(ActiveWrite {
            bytes,
            is_idr: item.au.kind == FrameKind::IdrWithConfig,
            segment_id: item.au.segment_id,
        });
        Some((item.au, item.enqueued_at, effective_deadline))
    }

    #[cfg(test)]
    pub(crate) fn end_write(&mut self) {
        self.end_write_at(Instant::now(), Duration::ZERO);
    }

    pub(crate) fn end_write_at(&mut self, t_done: Instant, srtt: Duration) {
        let Some(done) = self.writing.take() else {
            return;
        };
        let hol = Self::hol_threshold(srtt);
        let occupied = self.queue.len();
        let head_age = self
            .queue
            .front()
            .map(|e| t_done.saturating_duration_since(e.enqueued_at))
            .unwrap_or_default();

        if done.is_idr {
            if matches!(
                self.startup,
                StartupPhase::IdrWriting { segment_id, .. }
                    if segment_id == done.segment_id && segment_id == self.active_segment_id
            ) {
                if occupied >= self.max_queue_frames || head_age >= hol {
                    let drain_window = Duration::from_millis(80).max(hol * 2);
                    self.startup = StartupPhase::StartupDraining {
                        segment_id: done.segment_id,
                        drain_deadline: t_done + drain_window,
                        prev_write_done: t_done,
                    };
                } else {
                    self.startup = StartupPhase::Steady;
                }
            }
            return;
        }

        if let StartupPhase::StartupDraining {
            segment_id,
            drain_deadline,
            ..
        } = self.startup
        {
            if segment_id != self.active_segment_id
                || self.queue.is_empty()
                || (occupied < self.max_queue_frames && head_age < hol)
            {
                self.startup = StartupPhase::Steady;
            } else {
                self.startup = StartupPhase::StartupDraining {
                    segment_id,
                    drain_deadline,
                    prev_write_done: t_done,
                };
            }
        }
    }

    pub(crate) fn has_pending(&self) -> bool {
        self.writing.is_some() || !self.queue.is_empty()
    }

    /// 检查队头帧驻留时间是否已超过 HoL 熔断阈值。
    pub fn is_head_stalled(&self, srtt: Duration, now: Instant) -> bool {
        let Some(entry) = self.queue.front() else {
            return false;
        };
        now.saturating_duration_since(entry.enqueued_at) >= Self::hol_threshold(srtt)
    }

    fn clear_queue(&mut self) {
        self.queue.clear();
        self.queued_bytes = 0;
    }

    pub fn is_awaiting_idr(&self) -> bool {
        self.awaiting_idr
    }

    pub fn active_segment_id(&self) -> u64 {
        self.active_segment_id
    }

    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes + self.writing.map_or(0, |w| w.bytes)
    }

    pub fn peak_queued_bytes(&self) -> usize {
        self.peak_queued_bytes
    }

    pub fn chain_breaks(&self) -> u64 {
        self.chain_breaks
    }

    pub fn dropped_dependent_while_broken(&self) -> u64 {
        self.dropped_dependent_while_broken
    }
}

/// 闭合 GOP 单向 QUIC 流的固定长度分段头（29 字节，Big-Endian）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoSegmentHeader {
    pub window_epoch: u64,
    pub segment_id: u64,
    pub codec: VideoCodec,
    pub codec_config_gen: u32,
    pub coded_width: u16,
    pub coded_height: u16,
    pub visible_width: u16,
    pub visible_height: u16,
}

impl VideoSegmentHeader {
    pub const WIRE_LEN: usize = 8 + 8 + 1 + 4 + 2 + 2 + 2 + 2;

    pub fn encode(&self) -> [u8; Self::WIRE_LEN] {
        let mut buf = [0u8; Self::WIRE_LEN];
        buf[0..8].copy_from_slice(&self.window_epoch.to_be_bytes());
        buf[8..16].copy_from_slice(&self.segment_id.to_be_bytes());
        buf[16] = self.codec as u8;
        buf[17..21].copy_from_slice(&self.codec_config_gen.to_be_bytes());
        buf[21..23].copy_from_slice(&self.coded_width.to_be_bytes());
        buf[23..25].copy_from_slice(&self.coded_height.to_be_bytes());
        buf[25..27].copy_from_slice(&self.visible_width.to_be_bytes());
        buf[27..29].copy_from_slice(&self.visible_height.to_be_bytes());
        buf
    }

    pub fn decode(buf: &[u8; Self::WIRE_LEN]) -> Result<Self> {
        let window_epoch = u64::from_be_bytes(buf[0..8].try_into().unwrap());
        let segment_id = u64::from_be_bytes(buf[8..16].try_into().unwrap());
        let codec = VideoCodec::from_u8(buf[16])?;
        let codec_config_gen = u32::from_be_bytes(buf[17..21].try_into().unwrap());
        let coded_width = u16::from_be_bytes(buf[21..23].try_into().unwrap());
        let coded_height = u16::from_be_bytes(buf[23..25].try_into().unwrap());
        let visible_width = u16::from_be_bytes(buf[25..27].try_into().unwrap());
        let visible_height = u16::from_be_bytes(buf[27..29].try_into().unwrap());
        if visible_width == 0
            || visible_height == 0
            || coded_width < visible_width
            || coded_height < visible_height
        {
            return Err(NnError::Protocol("视频分段头尺寸非法".into()));
        }
        Ok(Self {
            window_epoch,
            segment_id,
            codec,
            codec_config_gen,
            coded_width,
            coded_height,
            visible_width,
            visible_height,
        })
    }
}

/// 闭合 GOP 单向流内单帧二进制头（29 字节，Big-Endian）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFrameHeader {
    pub frame_seq: u64,
    pub pts_us: u64,
    pub geometry_epoch: u64,
    pub kind: FrameKind,
    pub payload_len: u32,
}

impl VideoFrameHeader {
    pub const WIRE_LEN: usize = 8 + 8 + 8 + 1 + 4;

    pub fn encode(&self) -> [u8; Self::WIRE_LEN] {
        let mut buf = [0u8; Self::WIRE_LEN];
        buf[0..8].copy_from_slice(&self.frame_seq.to_be_bytes());
        buf[8..16].copy_from_slice(&self.pts_us.to_be_bytes());
        buf[16..24].copy_from_slice(&self.geometry_epoch.to_be_bytes());
        buf[24] = self.kind as u8;
        buf[25..29].copy_from_slice(&self.payload_len.to_be_bytes());
        buf
    }

    pub fn decode(buf: &[u8; Self::WIRE_LEN]) -> Result<Self> {
        let frame_seq = u64::from_be_bytes(buf[0..8].try_into().unwrap());
        let pts_us = u64::from_be_bytes(buf[8..16].try_into().unwrap());
        let geometry_epoch = u64::from_be_bytes(buf[16..24].try_into().unwrap());
        let kind = FrameKind::from_u8(buf[24])?;
        let payload_len = u32::from_be_bytes(buf[25..29].try_into().unwrap());
        if (payload_len as usize) > MAX_VIDEO_FRAME_BYTES {
            return Err(NnError::FrameTooLarge {
                actual: payload_len as usize,
                limit: MAX_VIDEO_FRAME_BYTES,
            });
        }
        Ok(Self {
            frame_seq,
            pts_us,
            geometry_epoch,
            kind,
            payload_len,
        })
    }
}

pub async fn write_video_segment_header<W: AsyncWrite + Unpin>(
    writer: &mut W,
    header: &VideoSegmentHeader,
) -> Result<()> {
    writer.write_all(&header.encode()).await?;
    Ok(())
}

pub async fn read_video_segment_header<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<VideoSegmentHeader> {
    let mut buf = [0u8; VideoSegmentHeader::WIRE_LEN];
    reader.read_exact(&mut buf).await?;
    VideoSegmentHeader::decode(&buf)
}

/// 使用调用方复用的 `scratch` 缓冲区写入单帧（≤ 128 KiB 高频帧零每帧堆分配 + 单次合并写入，避免 QUIC 帧头/载荷拆包）。
pub async fn write_video_frame_with_buf<W: AsyncWrite + Unpin>(
    writer: &mut W,
    au: &EncodedAccessUnit,
    scratch: &mut Vec<u8>,
) -> Result<()> {
    if au.payload.len() > MAX_VIDEO_FRAME_BYTES {
        return Err(NnError::FrameTooLarge {
            actual: au.payload.len(),
            limit: MAX_VIDEO_FRAME_BYTES,
        });
    }
    let header = VideoFrameHeader {
        frame_seq: au.frame_seq,
        pts_us: au.pts_us,
        geometry_epoch: au.geometry_epoch,
        kind: au.kind,
        payload_len: au.payload.len() as u32,
    };
    let hdr_bytes = header.encode();
    if au.payload.len() <= 128 * 1024 {
        scratch.clear();
        scratch.reserve(VideoFrameHeader::WIRE_LEN + au.payload.len());
        scratch.extend_from_slice(&hdr_bytes);
        scratch.extend_from_slice(&au.payload);
        writer.write_all(scratch).await?;
    } else {
        writer.write_all(&hdr_bytes).await?;
        for chunk in au.payload.chunks(128 * 1024) {
            writer.write_all(chunk).await?;
        }
    }
    Ok(())
}

pub async fn write_video_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    au: &EncodedAccessUnit,
) -> Result<()> {
    let mut scratch = Vec::new();
    write_video_frame_with_buf(writer, au, &mut scratch).await
}

/// 读取流内下一帧；正常 `FIN` 到达 EOF 时返回 `Ok(None)`，超限或损坏返回 `Err`。
pub async fn read_video_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    seg: &VideoSegmentHeader,
) -> Result<Option<EncodedAccessUnit>> {
    let Some(hdr) = read_video_frame_header(reader).await? else {
        return Ok(None);
    };
    read_video_payload(reader, seg, hdr).await.map(Some)
}

pub(crate) async fn read_video_frame_header<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<Option<VideoFrameHeader>> {
    let mut first = [0u8; 1];
    match reader.read(&mut first).await? {
        0 => return Ok(None), // 正常 FIN 结束闭合 GOP 分段
        1 => {}
        _ => unreachable!(),
    }
    let mut rest = [0u8; VideoFrameHeader::WIRE_LEN - 1];
    reader.read_exact(&mut rest).await?;
    let mut hdr_buf = [0u8; VideoFrameHeader::WIRE_LEN];
    hdr_buf[0] = first[0];
    hdr_buf[1..].copy_from_slice(&rest);
    VideoFrameHeader::decode(&hdr_buf).map(Some)
}

pub(crate) async fn read_video_payload<R: AsyncRead + Unpin>(
    reader: &mut R,
    seg: &VideoSegmentHeader,
    hdr: VideoFrameHeader,
) -> Result<EncodedAccessUnit> {
    let mut payload = vec![0u8; hdr.payload_len as usize];
    reader.read_exact(&mut payload).await?;

    Ok(EncodedAccessUnit {
        window_epoch: seg.window_epoch,
        geometry_epoch: hdr.geometry_epoch,
        codec_config_gen: seg.codec_config_gen,
        segment_id: seg.segment_id,
        frame_seq: hdr.frame_seq,
        pts_us: hdr.pts_us,
        codec: seg.codec,
        kind: hdr.kind,
        coded_width: seg.coded_width,
        coded_height: seg.coded_height,
        visible_width: seg.visible_width,
        visible_height: seg.visible_height,
        payload: Bytes::from(payload),
    })
}

/// 接收端按窗口维护闭合 GOP 解码栅栏：
/// 1. 自动淘汰来自旧 `segment_id` 的迟到帧；
/// 2. 强制要求每个新分段首帧必须为 `IdrWithConfig`，杜绝孤立 P 帧送入解码器造成花屏；
/// 3. 可靠流兼容旧发送方的跨窗口编号。纠错抢先交付仅允许紧邻后继。
#[derive(Debug, Default)]
pub struct WindowDecodeFence {
    highest_segment_id: u64,
    segment_synced: bool,
    last_frame_seq: Option<u64>,
    format: Option<(u32, u64, VideoCodec, u16, u16, u16, u16)>,
    pub delivered_frames: u64,
    pub fec_recovered_frames: u64,
    pub rejected_stale_segment_frames: u64,
    pub rejected_orphan_p_frames: u64,
}

impl WindowDecodeFence {
    pub fn highest_segment_id(&self) -> u64 {
        self.highest_segment_id
    }
}

#[derive(Debug, Default)]
pub struct VideoReceiverHub {
    windows: HashMap<u64, WindowDecodeFence>,
}

impl VideoReceiverHub {
    pub fn accept_for_decode(&mut self, au: &EncodedAccessUnit) -> bool {
        self.accept(au, false)
    }

    pub fn accept_fec_recovered(&mut self, au: &EncodedAccessUnit) -> bool {
        self.accept(au, true)
    }

    pub(crate) fn duplicate(&self, au: &EncodedAccessUnit) -> bool {
        self.windows.get(&au.window_epoch).is_some_and(|f| {
            au.segment_id < f.highest_segment_id
                || (au.segment_id == f.highest_segment_id
                    && f.last_frame_seq.is_some_and(|n| au.frame_seq <= n))
        })
    }

    fn accept(&mut self, au: &EncodedAccessUnit, fec: bool) -> bool {
        let stale = self.duplicate(au);
        let f = self.windows.entry(au.window_epoch).or_default();
        if stale {
            f.rejected_stale_segment_frames = f.rejected_stale_segment_frames.saturating_add(1);
            return false;
        }
        let fmt = (
            au.codec_config_gen,
            au.geometry_epoch,
            au.codec,
            au.coded_width,
            au.coded_height,
            au.visible_width,
            au.visible_height,
        );
        let new_segment = !f.segment_synced || au.segment_id > f.highest_segment_id;
        if new_segment {
            if au.kind != FrameKind::IdrWithConfig
                || f.format.is_some_and(|prev| {
                    fmt.0 < prev.0 || fmt.1 < prev.1 || (fmt.2 != prev.2 && fmt.0 <= prev.0)
                })
            {
                f.rejected_orphan_p_frames = f.rejected_orphan_p_frames.saturating_add(1);
                return false;
            }
            f.highest_segment_id = au.segment_id;
            f.segment_synced = true;
            f.format = Some(fmt);
        } else if f.format != Some(fmt)
            || au.kind == FrameKind::IdrWithConfig
            || (fec && f.last_frame_seq.and_then(|n| n.checked_add(1)) != Some(au.frame_seq))
        {
            return false;
        }
        f.last_frame_seq = Some(au.frame_seq);
        f.delivered_frames = f.delivered_frames.saturating_add(1);
        if fec {
            f.fec_recovered_frames = f.fec_recovered_frames.saturating_add(1);
        }
        true
    }

    pub fn stats(&self, window_epoch: u64) -> Option<&WindowDecodeFence> {
        self.windows.get(&window_epoch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    fn sample_au(segment_id: u64, frame_seq: u64, kind: FrameKind, size: usize) -> Arc<EncodedAccessUnit> {
        Arc::new(EncodedAccessUnit {
            window_epoch: 1,
            geometry_epoch: 1,
            codec_config_gen: 1,
            segment_id,
            frame_seq,
            pts_us: frame_seq * 16_666,
            codec: VideoCodec::H264_8Bit,
            kind,
            coded_width: 1920,
            coded_height: 1088,
            visible_width: 1920,
            visible_height: 1080,
            payload: Bytes::from(vec![0xABu8; size]),
        })
    }

    #[test]
    fn alignment_and_codec_negotiation_work() {
        assert_eq!(align_coded_dimensions(801, 603).unwrap(), (816, 608));
        assert_eq!(align_coded_dimensions(1920, 1080).unwrap(), (1920, 1088));

        let host = CodecCapabilities {
            h264_8bit: true,
            hevc_8bit_main: true,
            hevc_10bit_main10: true,
            max_width: 3840,
            max_height: 2160,
            max_fps: 120,
            ..Default::default()
        };
        let browser_like = CodecCapabilities {
            h264_8bit: true,
            hevc_8bit_main: false,
            hevc_10bit_main10: false,
            max_width: 1920,
            max_height: 1080,
            max_fps: 60,
            ..Default::default()
        };
        let negotiated = negotiate_video_profile(&host, &browser_like).unwrap();
        assert_eq!(negotiated.codec, VideoCodec::H264_8Bit);
        assert_eq!(negotiated.max_width, 1920);
        assert_eq!(negotiated.max_fps, 60);

        // 默认不自动选 Main10，即使双端能力位均支持
        let negotiated_default = negotiate_video_profile(&host, &host).unwrap();
        assert_eq!(negotiated_default.codec, VideoCodec::Hevc8BitMain);
        assert_eq!(negotiated_default.color_space, VideoColorSpace::SdrBt709);

        // RD-036 分档帧率上限交集校验：4:2:0 支持 144 fps，4:4:4 仅支持 60 fps
        let high_host = CodecCapabilities {
            h264_8bit: true,
            hevc_8bit_main: true,
            hevc_10bit_main10: true,
            hevc_8bit_444: true,
            hevc_10bit_444: true,
            hdr10_pq: true,
            max_width: 3840,
            max_height: 2160,
            max_fps: 144,
            max_bitrate_mbps: 500,
            max_fps_444: 60,
            max_fps_hdr10: 120,
        };
        let high_ctrl = CodecCapabilities {
            max_fps_444: 120,
            max_fps_hdr10: 144,
            ..high_host.clone()
        };
        let p444 = negotiate_video_profile_v2(
            &high_host,
            &high_ctrl,
            &StreamPreferences {
                prefer_444: true,
                prefer_hdr: false,
                ..Default::default()
            },
            true,
            None,
            &[],
            2,
        )
        .unwrap();
        assert_eq!(p444.codec, VideoCodec::Hevc8Bit444);
        assert_eq!(p444.max_fps, 60);

        let phdr444 = negotiate_video_profile_v2(
            &high_host,
            &high_ctrl,
            &StreamPreferences {
                prefer_444: true,
                prefer_hdr: true,
                ..Default::default()
            },
            true,
            None,
            &[],
            2,
        )
        .unwrap();
        assert_eq!(phdr444.codec, VideoCodec::Hevc10Bit444);
        assert_eq!(phdr444.color_space, VideoColorSpace::Hdr10PqBt2020);
        assert_eq!(phdr444.max_fps, 60);

        // WebRTC H264_8Bit 硬约束清零全部 HEVC / 4:4:4 位
        let p_webrtc = negotiate_video_profile_v2(
            &high_host,
            &high_ctrl,
            &StreamPreferences {
                prefer_444: true,
                prefer_hdr: true,
                ..Default::default()
            },
            true,
            Some(VideoCodec::H264_8Bit),
            &[],
            2,
        )
        .unwrap();
        assert_eq!(p_webrtc.codec, VideoCodec::H264_8Bit);

        // 排除集扣空后报错，绝不静默强推
        assert!(negotiate_video_profile_v2(
            &high_host,
            &high_ctrl,
            &StreamPreferences::default(),
            false,
            None,
            &[VideoCodec::Hevc8BitMain, VideoCodec::H264_8Bit],
            2,
        )
        .is_err());
    }

    #[test]
    fn rd007_two_phase_idr_startup_and_bounded_drain_survives_79ms_block_at_144fps() {
        let srtt = Duration::from_millis(2);
        let t0 = Instant::now();
        let frame_step = Duration::from_micros(6944); // 144 fps

        for block_ms in [35u64, 42, 79] {
            let mut q = SubscriberVideoQueue::new(16 * 1024 * 1024, 6);
            // t=0: IDR 入队并立即开始写出
            assert_eq!(
                q.push_with_srtt(sample_au(1, 1, FrameKind::IdrWithConfig, 400_000), t0, srtt),
                EnqueueDecision::RecoveredWithNewIdr
            );
            assert!(q.is_in_startup_phase());
            let (idr, _, idr_dl) = q.begin_write_at(t0, srtt).unwrap();
            assert_eq!(idr.frame_seq, 1);
            assert!(idr_dl >= t0 + Duration::from_millis(80));

            // IDR 本地写阻塞 block_ms 期间，144 fps 源持续产帧 P1..P11 陆续入队（均不触 6 槽断链）
            let n_during = block_ms * 1000 / 6944;
            for i in 1..=n_during {
                let ts = t0 + frame_step * (i as u32);
                assert_eq!(
                    q.push_with_srtt(sample_au(1, 1 + i, FrameKind::Predicted, 40_000), ts, srtt),
                    EnqueueDecision::Enqueued,
                    "block_ms={block_ms} P{i} should enqueue during IdrWriting"
                );
            }

            // t_done = t0 + block_ms：IDR 写完，进入 StartupDraining
            let t_done = t0 + Duration::from_millis(block_ms);
            q.end_write_at(t_done, srtt);
            if block_ms >= 35 {
                assert!(q.is_in_startup_phase(), "block_ms={block_ms} must enter StartupDraining");
            }

            // 模拟 P1 开始写出（耗时 3ms）前，下一帧 P_next（如 block=79ms 时的 P12）提前到达
            let (p1, _, p1_dl) = q.begin_write_at(t_done, srtt).unwrap();
            assert_eq!(p1.frame_seq, 2);
            assert!(p1_dl > t_done + Duration::from_millis(20));

            let p_extra_seq = 1 + n_during + 1;
            let p_extra_ts = t_done + Duration::from_millis(1);
            assert_eq!(
                q.push_with_srtt(
                    sample_au(1, p_extra_seq, FrameKind::Predicted, 40_000),
                    p_extra_ts,
                    srtt
                ),
                EnqueueDecision::Enqueued,
                "block_ms={block_ms} post-IDR frame arriving during StartupDraining must fit 14-slot window"
            );

            // 排空期每帧写 3ms，顺序排空全部积压，零断链并回到 Steady
            let mut cur_t = t_done + Duration::from_millis(3);
            assert!(cur_t < p1_dl);
            q.end_write_at(cur_t, srtt);

            let mut drained = 1usize;
            while let Some((f, _, dl)) = q.begin_write_at(cur_t, srtt) {
                cur_t += Duration::from_millis(3);
                assert!(
                    cur_t < dl,
                    "block_ms={block_ms} seq={} exceeded per-frame drain deadline",
                    f.frame_seq
                );
                q.end_write_at(cur_t, srtt);
                drained += 1;
            }
            assert_eq!(drained as u64, n_during + 1);
            assert!(!q.is_awaiting_idr());
            assert!(!q.is_in_startup_phase());
            assert_eq!(q.chain_breaks(), 0);
        }

        // 超过排空总上界 D (t_done + 80ms) 时必须熔断，绝不无限滞留
        let mut q2 = SubscriberVideoQueue::new(16 * 1024 * 1024, 6);
        q2.push_with_srtt(sample_au(1, 1, FrameKind::IdrWithConfig, 400_000), t0, srtt);
        let _ = q2.begin_write_at(t0, srtt).unwrap();
        for i in 1..=8u64 {
            q2.push_with_srtt(
                sample_au(1, 1 + i, FrameKind::Predicted, 40_000),
                t0 + frame_step * (i as u32),
                srtt,
            );
        }
        let t_done = t0 + Duration::from_millis(60);
        q2.end_write_at(t_done, srtt);
        assert!(q2.is_in_startup_phase());
        // 超过 D = t_done + 80ms 后新帧到达触发整段熔断
        assert_eq!(
            q2.push_with_srtt(
                sample_au(1, 10, FrameKind::Predicted, 40_000),
                t_done + Duration::from_millis(81),
                srtt
            ),
            EnqueueDecision::PausedAwaitingIdr
        );
        assert!(q2.is_awaiting_idr());
        assert!(!q2.is_in_startup_phase());
    }

    #[test]
    fn pre_encode_slot_coalesces_raw_frames_without_touching_encoded_chain() {
        let mut slot = PreEncodeSlot::default();
        assert_eq!(slot.push_latest(1), None);
        assert_eq!(slot.push_latest(2), Some(1));
        assert_eq!(slot.push_latest(3), Some(2));
        assert_eq!(slot.overwritten_count(), 2);
        assert_eq!(slot.take_next(), Some(3));
        assert_eq!(slot.take_next(), None);
    }

    #[test]
    fn subscriber_queue_never_forwards_broken_p_chain_and_idr_cooldown_prevents_avalanche() {
        let now = Instant::now();
        let mut q = SubscriberVideoQueue::new(100_000, 3);
        let mut idr = IdrController::new(Duration::from_millis(500), 10_000_000, 1_000_000, 20_000_000);

        // 首帧必须 IDR 才能解禁
        assert_eq!(
            q.push(sample_au(1, 1, FrameKind::Predicted, 10_000), now),
            EnqueueDecision::PausedAwaitingIdr
        );
        assert_eq!(
            q.push(sample_au(1, 2, FrameKind::IdrWithConfig, 40_000), now),
            EnqueueDecision::RecoveredWithNewIdr
        );
        assert_eq!(
            q.push(sample_au(1, 3, FrameKind::Predicted, 40_000), now),
            EnqueueDecision::Enqueued
        );

        // 非参考帧在预算满时可安全丢弃而不破坏参考链
        assert_eq!(
            q.push(sample_au(1, 4, FrameKind::NonReference, 30_000), now),
            EnqueueDecision::DroppedNonReference
        );
        assert!(!q.is_awaiting_idr());

        // 预测帧超预算：立即整段断链并暂停后续 P 帧，同时触发冷却降码率 IDR
        assert_eq!(
            q.push(sample_au(1, 5, FrameKind::Predicted, 30_000), now),
            EnqueueDecision::PausedAwaitingIdr
        );
        assert!(q.is_awaiting_idr());
        idr.request_recovery(true);
        assert!(idr.current_bitrate_bps() < 10_000_000);
        assert!(idr.poll_should_emit_idr(now));

        // 500ms 冷却期内二次请求合并但不立刻发 IDR（防雪崩）
        idr.request_recovery(true);
        assert!(!idr.poll_should_emit_idr(now + Duration::from_millis(100)));
        assert!(idr.poll_should_emit_idr(now + Duration::from_millis(500)));

        // 新分段 IDR 到达后恢复
        assert_eq!(
            q.push(sample_au(2, 6, FrameKind::IdrWithConfig, 35_000), now + Duration::from_millis(500)),
            EnqueueDecision::RecoveredWithNewIdr
        );
        assert_eq!(q.active_segment_id(), 2);
        assert!(!q.is_awaiting_idr());
    }

    #[tokio::test]
    async fn closed_gop_wire_framing_and_decode_fence_reject_stale_and_orphan_frames() {
        let (mut tx, mut rx) = duplex(128 * 1024);
        let seg = VideoSegmentHeader {
            window_epoch: 1,
            segment_id: 2,
            codec: VideoCodec::H264_8Bit,
            codec_config_gen: 1,
            coded_width: 1920,
            coded_height: 1088,
            visible_width: 1920,
            visible_height: 1080,
        };
        let f1 = sample_au(2, 10, FrameKind::IdrWithConfig, 2048);
        let f2 = sample_au(2, 11, FrameKind::Predicted, 1024);

        let writer = tokio::spawn(async move {
            write_video_segment_header(&mut tx, &seg).await.unwrap();
            write_video_frame(&mut tx, &f1).await.unwrap();
            write_video_frame(&mut tx, &f2).await.unwrap();
        });

        let got_seg = read_video_segment_header(&mut rx).await.unwrap();
        assert_eq!(got_seg, seg);
        let mut hub = VideoReceiverHub::default();

        // 模拟一条未以 IDR 起手的孤立新段 P 帧 -> 必须拒绝
        assert!(!hub.accept_for_decode(&sample_au(2, 9, FrameKind::Predicted, 512)));

        let r1 = read_video_frame(&mut rx, &got_seg).await.unwrap().unwrap();
        assert!(hub.accept_for_decode(&r1));
        let r2 = read_video_frame(&mut rx, &got_seg).await.unwrap().unwrap();
        assert!(hub.accept_for_decode(&r2));
        // EOF (FIN) 返回 None
        assert!(read_video_frame(&mut rx, &got_seg).await.unwrap().is_none());

        // 来自旧段 (segment_id=1) 的迟到帧 -> 必须拒绝
        assert!(!hub.accept_for_decode(&sample_au(1, 99, FrameKind::IdrWithConfig, 512)));
        let st = hub.stats(1).unwrap();
        assert_eq!(st.delivered_frames, 2);
        assert_eq!(st.rejected_orphan_p_frames, 1);
        assert_eq!(st.rejected_stale_segment_frames, 1);
        writer.await.unwrap();
    }

    #[test]
    fn writing_budget_and_deadline_are_never_forgiven_on_a_new_segment() {
        let mut q = SubscriberVideoQueue::new(1024, 4);
        let now = Instant::now();
        let due = now + SubscriberVideoQueue::hol_threshold(Duration::from_millis(9));
        let idr = FrameKind::IdrWithConfig;
        assert_eq!(
            q.push_until(sample_au(1, 1, idr, 800), now, due),
            EnqueueDecision::RecoveredWithNewIdr
        );
        let (_, entered, actual) = q.begin_write().unwrap();
        assert_eq!(actual - entered, Duration::from_millis(25));
        assert_eq!(
            q.push(sample_au(2, 2, idr, 300), now),
            EnqueueDecision::PausedAwaitingIdr
        );
        assert_eq!(q.queued_bytes(), 800);
        assert!(q.is_awaiting_idr());
        q.end_write();
        assert_eq!(
            q.push(sample_au(3, 3, idr, 1025), now),
            EnqueueDecision::PausedAwaitingIdr
        );
        assert_eq!(
            q.push(sample_au(4, 4, idr, 100), now),
            EnqueueDecision::RecoveredWithNewIdr
        );
        let _held = q.begin_write().unwrap();
        for i in 5..8 {
            assert_eq!(
                q.push(sample_au(4, i, FrameKind::Predicted, 100), now),
                EnqueueDecision::Enqueued
            );
        }
        assert_eq!(
            q.push(sample_au(4, 8, FrameKind::Predicted, 100), now),
            EnqueueDecision::PausedAwaitingIdr
        );
        assert_eq!(q.queued_bytes(), 100);
        assert_eq!(
            q.push(sample_au(5, 9, idr, 900), now),
            EnqueueDecision::RecoveredWithNewIdr
        );
        assert_eq!(q.peak_queued_bytes(), 1000);
        q.end_write();
        assert_eq!(q.begin_write().unwrap().0.segment_id, 5);
        let mut protocol = SubscriberVideoQueue::new(10 * 1024 * 1024, 4);
        assert_eq!(
            protocol.push(sample_au(1, 1, idr, MAX_VIDEO_FRAME_BYTES + 1), now),
            EnqueueDecision::PausedAwaitingIdr
        );
    }

    #[tokio::test]
    async fn partial_header_or_large_payload_cannot_be_resumed_after_expiry() {
        use tokio::io::AsyncReadExt;
        let au = sample_au(1, 1, FrameKind::IdrWithConfig, 256 * 1024);
        for limit in [3, VideoFrameHeader::WIRE_LEN + 128 * 1024] {
            let (mut writer, mut reader) = duplex(limit);
            let mut scratch = Vec::new();
            let result = tokio::time::timeout(
                Duration::from_millis(12),
                write_video_frame_with_buf(&mut writer, &au, &mut scratch),
            )
            .await;
            assert!(result.is_err());
            assert!(scratch.capacity() <= 128 * 1024 + VideoFrameHeader::WIRE_LEN);
            drop(writer);
            let mut sent = vec![];
            reader.read_to_end(&mut sent).await.unwrap();
            assert_eq!(sent.len(), limit);
        }
    }
}
