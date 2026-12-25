//! 低延迟系统音频管线（纯 Rust 零 C 工具链依赖）：
//! - 48 kHz 双声道 20ms 帧（每帧 960 采样/声道）；
//! - 内置标准 Intel/DVI IMA-ADPCM 4:1 无缝帧独立压缩（384 kbps，编解码耗时 < 0.05 ms，单包丢失零扩散）；
//! - 内置静音抑制 DTX（远端无声时自动降为 0 kbps）；
//! - 独立 `StreamKind::Audio` (0x05) 高优先级 QUIC 单向流承载，绝不被大文件或视频突发阻塞。

use bytes::{BufMut, Bytes, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::{NnError, Result};

pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u8 = 2;
pub const AUDIO_FRAME_SAMPLES_PER_CH: usize = 960; // 20ms @ 48kHz
pub const MAX_AUDIO_PAYLOAD_BYTES: usize = 64 * 1024;
pub const AUDIO_SILENCE_PEAK_THRESHOLD: i16 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AudioCodec {
    Pcm16Le = 1,
    ImaAdpcm = 2,
}

impl AudioCodec {
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            1 => Ok(Self::Pcm16Le),
            2 => Ok(Self::ImaAdpcm),
            other => Err(NnError::Protocol(format!("未知音频编码格式: {other}"))),
        }
    }
}

/// 单个独立可解音频帧（20ms 典型粒度）。
#[derive(Debug, Clone)]
pub struct AudioPacket {
    pub pts_us: u64,
    pub sample_rate: u32,
    pub channels: u8,
    pub codec: AudioCodec,
    pub payload: Bytes,
}

impl AudioPacket {
    /// 从交错 `i16` PCM 编码为紧凑 IMA-ADPCM 音频包；若整帧静音则返回 `None`（DTX 0 kbps）。
    pub fn encode_pcm_if_audible(
        pts_us: u64,
        sample_rate: u32,
        channels: u8,
        pcm_interleaved: &[i16],
    ) -> Option<Self> {
        if pcm_interleaved.is_empty() || channels == 0 || channels > 2 {
            return None;
        }
        if is_silent_pcm(pcm_interleaved, AUDIO_SILENCE_PEAK_THRESHOLD) {
            return None;
        }
        let payload = encode_ima_adpcm_interleaved(pcm_interleaved, channels);
        Some(Self {
            pts_us,
            sample_rate,
            channels,
            codec: AudioCodec::ImaAdpcm,
            payload,
        })
    }

    /// 解码为交错 `i16` PCM 采样（可直接送 macOS AVAudioEngine / Windows WASAPI 播放）。
    pub fn decode_to_pcm(&self) -> Result<Vec<i16>> {
        match self.codec {
            AudioCodec::Pcm16Le => {
                if !self.payload.len().is_multiple_of(2) {
                    return Err(NnError::Protocol("PCM16 音频字节长度非偶数".into()));
                }
                let mut out = Vec::with_capacity(self.payload.len() / 2);
                for &chunk in self.payload.as_chunks::<2>().0 {
                    out.push(i16::from_le_bytes(chunk));
                }
                Ok(out)
            }
            AudioCodec::ImaAdpcm => decode_ima_adpcm_interleaved(&self.payload, self.channels),
        }
    }
}

/// 静音检测（DTX）：避免空载桌面持续上传无效背景零帧。
pub fn is_silent_pcm(samples: &[i16], peak_threshold: i16) -> bool {
    let thresh = peak_threshold.unsigned_abs();
    !samples.iter().any(|&s| s.unsigned_abs() > thresh)
}

/// 将一帧音频写入 `StreamKind::Audio` QUIC 单向流（20 字节固定头 + 载荷）。
pub async fn write_audio_packet<W: AsyncWrite + Unpin>(
    writer: &mut W,
    pkt: &AudioPacket,
) -> Result<()> {
    if pkt.payload.len() > MAX_AUDIO_PAYLOAD_BYTES {
        return Err(NnError::FrameTooLarge {
            actual: pkt.payload.len(),
            limit: MAX_AUDIO_PAYLOAD_BYTES,
        });
    }
    let mut buf = Vec::with_capacity(20 + pkt.payload.len());
    buf.extend_from_slice(&pkt.pts_us.to_be_bytes());
    buf.extend_from_slice(&pkt.sample_rate.to_be_bytes());
    buf.push(pkt.channels);
    buf.push(pkt.codec as u8);
    buf.extend_from_slice(&0u16.to_be_bytes());
    buf.extend_from_slice(&(pkt.payload.len() as u32).to_be_bytes());
    buf.extend_from_slice(&pkt.payload);
    writer.write_all(&buf).await?;
    Ok(())
}

/// 从 `StreamKind::Audio` 流读取下一帧音频；流优雅结束返回 `Ok(None)`。
pub async fn read_audio_packet<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<AudioPacket>> {
    let mut hdr = [0u8; 20];
    match reader.read_exact(&mut hdr).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let pts_us = u64::from_be_bytes(hdr[0..8].try_into().unwrap());
    let sample_rate = u32::from_be_bytes(hdr[8..12].try_into().unwrap());
    let channels = hdr[12];
    let codec = AudioCodec::from_u8(hdr[13])?;
    let len = u32::from_be_bytes(hdr[16..20].try_into().unwrap()) as usize;
    if channels == 0 || channels > 2 {
        return Err(NnError::Protocol(format!("非法音频声道数: {channels}")));
    }
    if len > MAX_AUDIO_PAYLOAD_BYTES {
        return Err(NnError::FrameTooLarge {
            actual: len,
            limit: MAX_AUDIO_PAYLOAD_BYTES,
        });
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    Ok(Some(AudioPacket {
        pts_us,
        sample_rate,
        channels,
        codec,
        payload: Bytes::from(payload),
    }))
}

// ============================================================================
// 标准 Intel/DVI IMA-ADPCM 帧独立编解码器（4:1 压缩，每包自带初始预测状态）
// ============================================================================

const IMA_INDEX_TABLE: [i32; 16] = [
    -1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8,
];

const IMA_STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

#[derive(Clone, Copy)]
struct ImaState {
    predictor: i32,
    index: i32,
}

impl ImaState {
    #[inline]
    fn encode_sample(&mut self, sample: i16) -> u8 {
        let step = IMA_STEP_TABLE[self.index as usize];
        let mut diff = i32::from(sample) - self.predictor;
        let mut nibble: u8 = 0;
        if diff < 0 {
            nibble = 8;
            diff = -diff;
        }
        let mut vpdiff = step >> 3;
        if diff >= step {
            nibble |= 4;
            diff -= step;
            vpdiff += step;
        }
        if diff >= (step >> 1) {
            nibble |= 2;
            diff -= step >> 1;
            vpdiff += step >> 1;
        }
        if diff >= (step >> 2) {
            nibble |= 1;
            vpdiff += step >> 2;
        }
        if (nibble & 8) != 0 {
            self.predictor -= vpdiff;
        } else {
            self.predictor += vpdiff;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);
        self.index = (self.index + IMA_INDEX_TABLE[nibble as usize]).clamp(0, 88);
        nibble
    }

    #[inline]
    fn decode_nibble(&mut self, nibble: u8) -> i16 {
        let step = IMA_STEP_TABLE[self.index as usize];
        let mut vpdiff = step >> 3;
        if (nibble & 4) != 0 {
            vpdiff += step;
        }
        if (nibble & 2) != 0 {
            vpdiff += step >> 1;
        }
        if (nibble & 1) != 0 {
            vpdiff += step >> 2;
        }
        if (nibble & 8) != 0 {
            self.predictor -= vpdiff;
        } else {
            self.predictor += vpdiff;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);
        self.index = (self.index + IMA_INDEX_TABLE[(nibble & 0x0f) as usize]).clamp(0, 88);
        self.predictor as i16
    }
}

/// 编码交错 PCM 为独立 IMA-ADPCM 帧：
/// 布局：`[u32 frames_per_ch]` + 每个声道 `[i16 init_sample, u8 init_index, u8 pad]` + 逐采样打包半字节（低 4 位先，高 4 位后）。
pub fn encode_ima_adpcm_interleaved(pcm: &[i16], channels: u8) -> Bytes {
    let ch = channels.clamp(1, 2) as usize;
    let frames = pcm.len() / ch;
    if frames == 0 {
        return Bytes::new();
    }
    let remaining_nibbles = (frames - 1) * ch;
    let packed_bytes = remaining_nibbles.div_ceil(2);
    let mut out = BytesMut::with_capacity(4 + ch * 4 + packed_bytes);
    out.put_u32(frames as u32);

    let mut states = [ImaState {
        predictor: 0,
        index: 0,
    }; 2];
    for c in 0..ch {
        let first = pcm[c];
        let init_idx = if frames > 1 {
            let delta = (i32::from(pcm[ch + c]) - i32::from(first)).abs();
            IMA_STEP_TABLE
                .iter()
                .position(|&s| s >= delta)
                .unwrap_or(88) as u8
        } else {
            0
        };
        states[c] = ImaState {
            predictor: i32::from(first),
            index: i32::from(init_idx),
        };
        out.put_i16_le(first);
        out.put_u8(init_idx);
        out.put_u8(0);
    }

    let mut pending_low: Option<u8> = None;
    for f in 1..frames {
        for c in 0..ch {
            let nib = states[c].encode_sample(pcm[f * ch + c]);
            if let Some(low) = pending_low.take() {
                out.put_u8((nib << 4) | (low & 0x0f));
            } else {
                pending_low = Some(nib);
            }
        }
    }
    if let Some(low) = pending_low {
        out.put_u8(low & 0x0f);
    }
    out.freeze()
}

pub fn decode_ima_adpcm_interleaved(data: &[u8], channels: u8) -> Result<Vec<i16>> {
    let ch = channels as usize;
    if ch == 0 || ch > 2 {
        return Err(NnError::Protocol(format!("非法声道数: {channels}")));
    }
    let hdr_len = 4 + ch * 4;
    if data.len() < hdr_len {
        return Err(NnError::Protocol("IMA-ADPCM 帧头不完整".into()));
    }
    let frames = u32::from_be_bytes(data[0..4].try_into().unwrap()) as usize;
    if frames == 0 || frames > 48_000 {
        return Err(NnError::Protocol(format!("非法音频帧采样数: {frames}")));
    }
    let needed_nibbles = (frames - 1) * ch;
    let needed_bytes = needed_nibbles.div_ceil(2);
    if data.len() < hdr_len + needed_bytes {
        return Err(NnError::Protocol("IMA-ADPCM 音频载荷截断".into()));
    }

    let mut out = Vec::with_capacity(frames * ch);
    let mut states = [ImaState {
        predictor: 0,
        index: 0,
    }; 2];
    for (c, st) in states.iter_mut().enumerate().take(ch) {
        let base = 4 + c * 4;
        let first = i16::from_le_bytes([data[base], data[base + 1]]);
        let idx = (data[base + 2] as i32).clamp(0, 88);
        *st = ImaState {
            predictor: i32::from(first),
            index: idx,
        };
        out.push(first);
    }

    let payload = &data[hdr_len..];
    let mut nibble_idx = 0usize;
    for _ in 1..frames {
        for st in states.iter_mut().take(ch) {
            let byte = payload[nibble_idx / 2];
            let nib = if nibble_idx.is_multiple_of(2) {
                byte & 0x0f
            } else {
                (byte >> 4) & 0x0f
            };
            nibble_idx += 1;
            out.push(st.decode_nibble(nib));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ima_adpcm_stereo_48khz_roundtrip_high_snr() {
        // 生成 20ms 48kHz 双声道 440Hz / 880Hz 正弦波
        let mut pcm = Vec::with_capacity(AUDIO_FRAME_SAMPLES_PER_CH * 2);
        for i in 0..AUDIO_FRAME_SAMPLES_PER_CH {
            let t = i as f64 / AUDIO_SAMPLE_RATE as f64;
            let l = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 18_000.0) as i16;
            let r = ((2.0 * std::f64::consts::PI * 880.0 * t).sin() * 14_000.0) as i16;
            pcm.push(l);
            pcm.push(r);
        }
        let pkt = AudioPacket::encode_pcm_if_audible(12_345, AUDIO_SAMPLE_RATE, 2, &pcm)
            .expect("非静音帧应成功编码");
        // 原始 3840 字节压缩至约 972 字节（~4:1）
        assert!(pkt.payload.len() < 1024, "got {} bytes", pkt.payload.len());

        let decoded = pkt.decode_to_pcm().expect("解码成功");
        assert_eq!(decoded.len(), pcm.len());

        let sig_pow: f64 = pcm.iter().map(|&x| (x as f64).powi(2)).sum();
        let err_pow: f64 = pcm
            .iter()
            .zip(&decoded)
            .map(|(&a, &b)| (a as f64 - b as f64).powi(2))
            .sum();
        let snr_db = 10.0 * (sig_pow / err_pow.max(1.0)).log10();
        assert!(snr_db > 30.0, "IMA-ADPCM SNR 过低: {snr_db:.2} dB");
    }

    #[test]
    fn silence_suppression_drops_near_zero_frames() {
        let silent = vec![10i16, -12, 0, 5, -20, 18];
        assert!(AudioPacket::encode_pcm_if_audible(0, 48_000, 2, &silent).is_none());
    }

    #[tokio::test]
    async fn audio_wire_framing_roundtrip() {
        let pcm: Vec<i16> = (0..1920).map(|i| ((i * 73) % 10_000) as i16).collect();
        let pkt = AudioPacket::encode_pcm_if_audible(999_000, 48_000, 2, &pcm).unwrap();

        let (mut tx, mut rx) = tokio::io::duplex(8192);
        write_audio_packet(&mut tx, &pkt).await.unwrap();
        drop(tx);

        let got = read_audio_packet(&mut rx).await.unwrap().unwrap();
        assert_eq!(got.pts_us, 999_000);
        assert_eq!(got.sample_rate, 48_000);
        assert_eq!(got.channels, 2);
        assert_eq!(got.codec, AudioCodec::ImaAdpcm);
        assert_eq!(got.payload, pkt.payload);
        assert!(read_audio_packet(&mut rx).await.unwrap().is_none());
    }
}
