use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::{NnError, Result};
use crate::proto::{CodecCapabilities, MAX_VIDEO_FRAME_BYTES};

/// 过期/滞留视频分段流 `RESET_STREAM` 应用错误码。
pub const VIDEO_RESET_STALE_SEGMENT: u32 = 0x1001;
/// 硬件编码 NV12 像素对齐步长（防奇数宽高硬件编码报错）。
pub const CODED_DIM_ALIGNMENT: u16 = 16;

/// 支持的视频编码格式（严格区分位深与 Profile）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum VideoCodec {
    H264_8Bit = 1,
    Hevc8BitMain = 2,
    Hevc10BitMain10 = 3,
}

impl VideoCodec {
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            1 => Ok(Self::H264_8Bit),
            2 => Ok(Self::Hevc8BitMain),
            3 => Ok(Self::Hevc10BitMain10),
            other => Err(NnError::Protocol(format!("未知视频编码标识: {other}"))),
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

/// 双端视频编解码能力协商：
/// - `H.264 8-bit` 为跨端强制互通底线；
/// - 仅当双端均通过真实硬件试建声明支持 HEVC 时才优选 HEVC；
/// - 取双方分辨率与帧率上限交集。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NegotiatedVideoProfile {
    pub codec: VideoCodec,
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
}

pub fn negotiate_video_profile(
    host: &CodecCapabilities,
    controller: &CodecCapabilities,
) -> Result<NegotiatedVideoProfile> {
    let codec = if host.hevc_10bit_main10 && controller.hevc_10bit_main10 {
        VideoCodec::Hevc10BitMain10
    } else if host.hevc_8bit_main && controller.hevc_8bit_main {
        VideoCodec::Hevc8BitMain
    } else if host.h264_8bit && controller.h264_8bit {
        VideoCodec::H264_8Bit
    } else {
        return Err(NnError::Protocol(
            "双端编解码能力无交集（均未满足 H.264 8-bit 互通底线）".into(),
        ));
    };

    let max_width = host.max_width.min(controller.max_width);
    let max_height = host.max_height.min(controller.max_height);
    let max_fps = host.max_fps.min(controller.max_fps);
    if max_width == 0 || max_height == 0 || max_fps == 0 {
        return Err(NnError::Protocol("协商后的分辨率或帧率上限为 0".into()));
    }

    Ok(NegotiatedVideoProfile {
        codec,
        max_width,
        max_height,
        max_fps,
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

/// 单订阅者单窗口视频发送队列（有界内存 + 参考链完整性保护 + HoL 熔断判定）。
#[derive(Debug)]
pub struct SubscriberVideoQueue {
    max_queue_bytes: usize,
    max_queue_frames: usize,
    queue: VecDeque<(Arc<EncodedAccessUnit>, Instant)>,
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
            max_queue_bytes: max_queue_bytes.max(64 * 1024),
            max_queue_frames: max_queue_frames.max(2),
            queue: VecDeque::new(),
            queued_bytes: 0,
            awaiting_idr: true, // 新订阅者首帧必须从 IdrWithConfig 开始
            active_segment_id: 0,
            dropped_non_ref: 0,
            dropped_dependent_while_broken: 0,
            chain_breaks: 0,
            peak_queued_bytes: 0,
        }
    }

    /// 计算流内队头阻塞（HoL）熔断阈值：`max(25ms, 1.5 * srtt)`。
    pub fn hol_threshold(srtt: Duration) -> Duration {
        let scaled = Duration::from_secs_f64(srtt.as_secs_f64() * 1.5);
        scaled.max(Duration::from_millis(25))
    }

    /// 当外部检测到当前发送流滞留超过 HoL 阈值或发送出错时，显式断链等待新 IDR。
    pub fn mark_chain_broken(&mut self) {
        self.clear_queue();
        if !self.awaiting_idr {
            self.chain_breaks = self.chain_breaks.saturating_add(1);
        }
        self.awaiting_idr = true;
    }

    /// 按参考链不变量将编码单元入队：
    /// 1. 收到 `IdrWithConfig`：清空过时旧分段积压、解除断链状态并开启新闭合 GOP；
    /// 2. 处于 `awaiting_idr` 时：直接丢弃一切后续 P/非参考帧，绝不送坏链给解码器；
    /// 3. 队列超预算时：若是 `NonReference` 仅丢该帧；若是 `Predicted` 则整段断链并转入 `awaiting_idr`！
    pub fn push(&mut self, au: Arc<EncodedAccessUnit>, now: Instant) -> EnqueueDecision {
        let sz = au.byte_len();
        if au.kind == FrameKind::IdrWithConfig {
            self.clear_queue();
            self.awaiting_idr = false;
            self.active_segment_id = au.segment_id;
            self.queue.push_back((au, now));
            self.queued_bytes = sz;
            self.peak_queued_bytes = self.peak_queued_bytes.max(self.queued_bytes);
            return EnqueueDecision::RecoveredWithNewIdr;
        }

        if self.awaiting_idr {
            self.dropped_dependent_while_broken =
                self.dropped_dependent_while_broken.saturating_add(1);
            return EnqueueDecision::PausedAwaitingIdr;
        }

        let would_overflow = self.queue.len() >= self.max_queue_frames
            || self.queued_bytes.saturating_add(sz) > self.max_queue_bytes;
        if would_overflow {
            if au.kind.is_droppable_without_breaking_chain() {
                self.dropped_non_ref = self.dropped_non_ref.saturating_add(1);
                return EnqueueDecision::DroppedNonReference;
            }
            // 预测帧超预算：绝不可跳过单帧 P 帧继续发后续 P 帧，必须整段断链等待新 IDR
            self.mark_chain_broken();
            self.dropped_dependent_while_broken =
                self.dropped_dependent_while_broken.saturating_add(1);
            return EnqueueDecision::PausedAwaitingIdr;
        }

        self.queue.push_back((au, now));
        self.queued_bytes = self.queued_bytes.saturating_add(sz);
        self.peak_queued_bytes = self.peak_queued_bytes.max(self.queued_bytes);
        EnqueueDecision::Enqueued
    }

    pub fn pop_next(&mut self) -> Option<(Arc<EncodedAccessUnit>, Instant)> {
        let item = self.queue.pop_front()?;
        self.queued_bytes = self.queued_bytes.saturating_sub(item.0.byte_len());
        Some(item)
    }

    /// 检查队头帧驻留时间是否已超过 HoL 熔断阈值。
    pub fn is_head_stalled(&self, srtt: Duration, now: Instant) -> bool {
        let Some((_, enqueued_at)) = self.queue.front() else {
            return false;
        };
        now.saturating_duration_since(*enqueued_at) > Self::hol_threshold(srtt)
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
        self.queued_bytes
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
        writer.write_all(&au.payload).await?;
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
    let hdr = VideoFrameHeader::decode(&hdr_buf)?;

    let mut payload = vec![0u8; hdr.payload_len as usize];
    reader.read_exact(&mut payload).await?;

    Ok(Some(EncodedAccessUnit {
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
    }))
}

/// 接收端按窗口维护闭合 GOP 解码栅栏：
/// 1. 自动淘汰来自旧 `segment_id` 的迟到帧；
/// 2. 强制要求每个新分段首帧必须为 `IdrWithConfig`，杜绝孤立 P 帧送入解码器造成花屏；
/// 3. 同分段内若发生跳号（非连续非跳过参考帧）立即标脏等待新分段恢复。
#[derive(Debug, Default)]
pub struct WindowDecodeFence {
    highest_segment_id: u64,
    segment_synced: bool,
    last_frame_seq: Option<u64>,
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
    /// 校验一帧是否可安全送入解码器；返回 `true` 表示参考链完整可解码。
    pub fn accept_for_decode(&mut self, au: &EncodedAccessUnit) -> bool {
        let fence = self.windows.entry(au.window_epoch).or_default();

        if au.segment_id < fence.highest_segment_id {
            fence.rejected_stale_segment_frames =
                fence.rejected_stale_segment_frames.saturating_add(1);
            return false;
        }

        if au.segment_id > fence.highest_segment_id {
            if au.kind != FrameKind::IdrWithConfig {
                // 新分段未以参数集+IDR 起手：拒绝孤立 P 帧进入解码器
                fence.rejected_orphan_p_frames = fence.rejected_orphan_p_frames.saturating_add(1);
                return false;
            }
            fence.highest_segment_id = au.segment_id;
            fence.segment_synced = true;
            fence.last_frame_seq = Some(au.frame_seq);
            fence.delivered_frames = fence.delivered_frames.saturating_add(1);
            return true;
        }

        // 同分段后续帧
        if !fence.segment_synced {
            if au.kind == FrameKind::IdrWithConfig {
                fence.segment_synced = true;
                fence.last_frame_seq = Some(au.frame_seq);
                fence.delivered_frames = fence.delivered_frames.saturating_add(1);
                return true;
            }
            fence.rejected_orphan_p_frames = fence.rejected_orphan_p_frames.saturating_add(1);
            return false;
        }

        if let Some(prev) = fence.last_frame_seq {
            if au.frame_seq <= prev {
                fence.rejected_stale_segment_frames =
                    fence.rejected_stale_segment_frames.saturating_add(1);
                return false;
            }
        }
        fence.last_frame_seq = Some(au.frame_seq);
        fence.delivered_frames = fence.delivered_frames.saturating_add(1);
        true
    }

    /// 校验由弱网 FEC Datagram 0-RTT 还原出的帧是否可抢先送入解码器：
    /// - IDR 帧可立即开启新分段或解锁未同步分段（无需等待可靠流队头重传）；
    /// - 预测帧仅在恰好是下一连续序号（`prev + 1`）时抢先交付，绝不跳过中间 P 帧破坏 DPB 参考链；
    /// - 随后可靠单向流迟到的重复帧会被 `accept_for_decode` 按 `frame_seq <= prev` 自动幂等去重！
    pub fn accept_fec_recovered(&mut self, au: &EncodedAccessUnit) -> bool {
        let fence = self.windows.entry(au.window_epoch).or_default();

        if au.segment_id < fence.highest_segment_id {
            return false;
        }
        if au.kind == FrameKind::IdrWithConfig {
            if au.segment_id > fence.highest_segment_id || !fence.segment_synced {
                fence.highest_segment_id = au.segment_id;
                fence.segment_synced = true;
                fence.last_frame_seq = Some(au.frame_seq);
                fence.delivered_frames = fence.delivered_frames.saturating_add(1);
                fence.fec_recovered_frames = fence.fec_recovered_frames.saturating_add(1);
                return true;
            }
            if fence.last_frame_seq.is_some_and(|prev| au.frame_seq <= prev) {
                return false;
            }
            fence.last_frame_seq = Some(au.frame_seq);
            fence.delivered_frames = fence.delivered_frames.saturating_add(1);
            fence.fec_recovered_frames = fence.fec_recovered_frames.saturating_add(1);
            return true;
        }

        if au.segment_id == fence.highest_segment_id
            && fence.segment_synced
            && fence
                .last_frame_seq
                .is_some_and(|prev| au.frame_seq == prev.saturating_add(1))
        {
            fence.last_frame_seq = Some(au.frame_seq);
            fence.delivered_frames = fence.delivered_frames.saturating_add(1);
            fence.fec_recovered_frames = fence.fec_recovered_frames.saturating_add(1);
            return true;
        }

        false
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
        };
        let browser_like = CodecCapabilities {
            h264_8bit: true,
            hevc_8bit_main: false,
            hevc_10bit_main10: false,
            max_width: 1920,
            max_height: 1080,
            max_fps: 60,
        };
        let negotiated = negotiate_video_profile(&host, &browser_like).unwrap();
        assert_eq!(negotiated.codec, VideoCodec::H264_8Bit);
        assert_eq!(negotiated.max_width, 1920);
        assert_eq!(negotiated.max_fps, 60);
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
}
