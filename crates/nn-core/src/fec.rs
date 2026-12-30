//! 纯 Rust 零依赖系统码 GF(256) Reed-Solomon 前向纠错引擎（弱网 0-RTT 抗丢包恢复）：
//! - 基于标准本原多项式 `x^8 + x^4 + x^3 + x^2 + 1` (`0x11D`) 构造 Cauchy 编码矩阵（任意子方阵满秩可逆）；
//! - **系统码（Systematic）零额外开销**：前 `k` 个分片即为原始视频切片，无丢包时接收端零 GF(256) 计算直接拼帧；
//! - **0-RTT 任意/突发丢包恢复**：在 `k + m` 个分片中任意丢失最多 `m` 个分片（含连续突发丢包），
//!   接收端收到任意 `k` 个分片即可在亚毫秒内通过高斯消元原地数学还原整帧，无需等待重传！

use std::collections::{HashMap, VecDeque};

use bytes::Bytes;

use crate::error::{NnError, Result};
use crate::media::{EncodedAccessUnit, FrameKind, VideoCodec};
use crate::proto::MAX_VIDEO_FRAME_BYTES;

/// QUIC Datagram FEC 分片魔数 (`'F'`)。
pub const FEC_DATAGRAM_MAGIC: u8 = 0x46;
/// 单个 FEC 分片默认最大负载（控制在典型 1200B QUIC Datagram MTU 以内）。
pub const DEFAULT_FEC_SHARD_BYTES: usize = 1080;
/// 单帧最大允许切分的数据分片与冗余分片数（`k + m <= 255` 严格落在 GF(256) 域内，支持最高 ~216 KiB 4K 帧 0-RTT 纠错）。
pub const MAX_DATA_SHARDS: usize = 200;
pub const MAX_PARITY_SHARDS: usize = 50;
/// QUIC Datagram FEC 单帧最大载荷上限（覆盖绝大多数 1080p/1440p/4K P 帧与紧凑 IDR）。
pub const MAX_FEC_FRAME_BYTES: usize = MAX_DATA_SHARDS * DEFAULT_FEC_SHARD_BYTES;

/// FEC 分片固定二进制线头（61 字节 Big-Endian，自包含完整解码元数据，支持首包丢失时独立还原 IDR）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FecShardHeader {
    pub window_epoch: u64,
    pub geometry_epoch: u64,
    pub segment_id: u64,
    pub frame_seq: u64,
    pub pts_us: u64,
    pub orig_len: u32,
    pub codec_config_gen: u32,
    pub coded_width: u16,
    pub coded_height: u16,
    pub visible_width: u16,
    pub visible_height: u16,
    pub shard_index: u8,
    pub data_shards: u8,
    pub parity_shards: u8,
    pub codec_and_kind: u8,
}

impl FecShardHeader {
    pub const WIRE_LEN: usize = 61; // 1B magic + 60B fields

    pub fn pack_codec_kind(codec: VideoCodec, kind: FrameKind) -> u8 {
        ((codec as u8) << 4) | (kind as u8 & 0x0F)
    }

    pub fn unpack_codec_kind(v: u8) -> Result<(VideoCodec, FrameKind)> {
        let codec = VideoCodec::from_u8(v >> 4)?;
        let kind = FrameKind::from_u8(v & 0x0F)?;
        Ok((codec, kind))
    }

    pub fn encode(&self) -> [u8; Self::WIRE_LEN] {
        let mut buf = [0u8; Self::WIRE_LEN];
        buf[0] = FEC_DATAGRAM_MAGIC;
        buf[1..9].copy_from_slice(&self.window_epoch.to_be_bytes());
        buf[9..17].copy_from_slice(&self.geometry_epoch.to_be_bytes());
        buf[17..25].copy_from_slice(&self.segment_id.to_be_bytes());
        buf[25..33].copy_from_slice(&self.frame_seq.to_be_bytes());
        buf[33..41].copy_from_slice(&self.pts_us.to_be_bytes());
        buf[41..45].copy_from_slice(&self.orig_len.to_be_bytes());
        buf[45..49].copy_from_slice(&self.codec_config_gen.to_be_bytes());
        buf[49..51].copy_from_slice(&self.coded_width.to_be_bytes());
        buf[51..53].copy_from_slice(&self.coded_height.to_be_bytes());
        buf[53..55].copy_from_slice(&self.visible_width.to_be_bytes());
        buf[55..57].copy_from_slice(&self.visible_height.to_be_bytes());
        buf[57] = self.shard_index;
        buf[58] = self.data_shards;
        buf[59] = self.parity_shards;
        buf[60] = self.codec_and_kind;
        buf
    }

    pub fn decode(raw: &[u8]) -> Result<Self> {
        if raw.len() < Self::WIRE_LEN {
            return Err(NnError::Protocol("FEC 分片头长度不足".into()));
        }
        if raw[0] != FEC_DATAGRAM_MAGIC {
            return Err(NnError::Protocol(format!("非法 FEC 魔数: 0x{:02x}", raw[0])));
        }
        let orig_len = u32::from_be_bytes(raw[41..45].try_into().unwrap());
        if orig_len == 0 || (orig_len as usize) > MAX_VIDEO_FRAME_BYTES {
            return Err(NnError::FrameTooLarge {
                actual: orig_len as usize,
                limit: MAX_VIDEO_FRAME_BYTES,
            });
        }
        let shard_index = raw[57];
        let data_shards = raw[58];
        let parity_shards = raw[59];
        if data_shards == 0
            || (data_shards as usize) > MAX_DATA_SHARDS
            || (parity_shards as usize) > MAX_PARITY_SHARDS
            || (shard_index as usize) >= (data_shards as usize + parity_shards as usize)
        {
            return Err(NnError::Protocol("FEC 分片参数非法".into()));
        }
        Ok(Self {
            window_epoch: u64::from_be_bytes(raw[1..9].try_into().unwrap()),
            geometry_epoch: u64::from_be_bytes(raw[9..17].try_into().unwrap()),
            segment_id: u64::from_be_bytes(raw[17..25].try_into().unwrap()),
            frame_seq: u64::from_be_bytes(raw[25..33].try_into().unwrap()),
            pts_us: u64::from_be_bytes(raw[33..41].try_into().unwrap()),
            orig_len,
            codec_config_gen: u32::from_be_bytes(raw[45..49].try_into().unwrap()),
            coded_width: u16::from_be_bytes(raw[49..51].try_into().unwrap()),
            coded_height: u16::from_be_bytes(raw[51..53].try_into().unwrap()),
            visible_width: u16::from_be_bytes(raw[53..55].try_into().unwrap()),
            visible_height: u16::from_be_bytes(raw[55..57].try_into().unwrap()),
            shard_index,
            data_shards,
            parity_shards,
            codec_and_kind: raw[60],
        })
    }
}

// ==================== 编译期 GF(256) 查表算术（本原多项式 0x11D） ====================

struct GfTables {
    exp: [u8; 512],
    log: [u8; 256],
}

const GF: GfTables = {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x: u16 = 1;
    let mut i = 0usize;
    while i < 255 {
        exp[i] = x as u8;
        exp[i + 255] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if (x & 0x100) != 0 {
            x ^= 0x11D;
        }
        i += 1;
    }
    exp[510] = exp[0];
    exp[511] = exp[1];
    GfTables { exp, log }
};

#[inline(always)]
fn gf_mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        0
    } else {
        GF.exp[(GF.log[a as usize] as usize) + (GF.log[b as usize] as usize)]
    }
}

#[inline(always)]
fn gf_inv(a: u8) -> u8 {
    debug_assert!(a != 0);
    GF.exp[255 - (GF.log[a as usize] as usize)]
}

/// Cauchy 矩阵元素：`1 / (x_i ^ y_j)`，其中 `x_i = k + i`、`y_j = j`（互不相同，保证任意子方阵满秩可逆）。
#[inline(always)]
fn cauchy_coeff(k: usize, parity_row: usize, col: usize) -> u8 {
    let x = (k + parity_row) as u8;
    let y = col as u8;
    gf_inv(x ^ y)
}

/// 构造指定系数 `coeff` 的 4-bit 拆分查表（`low[16]` + `high[16]`），仅占 32 字节栈空间、零二进制 `.rodata` 膨胀，
/// 可直接载入 ARM NEON `vqtbl1q_u8` / x86 SSSE3 `pshufb` 向量寄存器实现 16 字节/周期吞吐。
#[inline(always)]
fn build_nibble_tables(coeff: u8) -> ([u8; 16], [u8; 16]) {
    let mut lo = [0u8; 16];
    let mut hi = [0u8; 16];
    let mut i = 0usize;
    while i < 16 {
        lo[i] = gf_mul(i as u8, coeff);
        hi[i] = gf_mul((i as u8) << 4, coeff);
        i += 1;
    }
    (lo, hi)
}

#[cfg(not(target_arch = "aarch64"))]
#[inline]
fn gf_mul_add_scalar(dst: &mut [u8], src: &[u8], coeff: u8) {
    let (lo, hi) = build_nibble_tables(coeff);
    // 无分支 4-bit 拆分查表：完全消除 `if s != 0` 分支误预测与二次间接寻址
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d ^= lo[(s & 0x0F) as usize] ^ hi[(s >> 4) as usize];
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn gf_mul_add_neon(dst: &mut [u8], src: &[u8], coeff: u8) {
    use std::arch::aarch64::{
        vandq_u8, vdupq_n_u8, veorq_u8, vld1q_u8, vqtbl1q_u8, vshrq_n_u8, vst1q_u8,
    };
    let len = dst.len().min(src.len());
    let (lo, hi) = build_nibble_tables(coeff);
    let mut i = 0usize;
    unsafe {
        let tbl_lo = vld1q_u8(lo.as_ptr());
        let tbl_hi = vld1q_u8(hi.as_ptr());
        let mask_0f = vdupq_n_u8(0x0F);
        while i + 16 <= len {
            let s = vld1q_u8(src.as_ptr().add(i));
            let d = vld1q_u8(dst.as_ptr().add(i));
            let s_lo = vandq_u8(s, mask_0f);
            let s_hi = vshrq_n_u8::<4>(s);
            let prod = veorq_u8(vqtbl1q_u8(tbl_lo, s_lo), vqtbl1q_u8(tbl_hi, s_hi));
            vst1q_u8(dst.as_mut_ptr().add(i), veorq_u8(d, prod));
            i += 16;
        }
    }
    if i < len {
        for (d, &s) in dst[i..len].iter_mut().zip(src[i..len].iter()) {
            *d ^= lo[(s & 0x0F) as usize] ^ hi[(s >> 4) as usize];
        }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "ssse3")]
unsafe fn gf_mul_add_ssse3(dst: &mut [u8], src: &[u8], coeff: u8) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let len = dst.len().min(src.len());
    let (lo, hi) = build_nibble_tables(coeff);
    let tbl_lo = _mm_loadu_si128(lo.as_ptr() as *const __m128i);
    let tbl_hi = _mm_loadu_si128(hi.as_ptr() as *const __m128i);
    let mask_0f = _mm_set1_epi8(0x0F);
    let mut i = 0usize;
    while i + 16 <= len {
        let s = _mm_loadu_si128(src.as_ptr().add(i) as *const __m128i);
        let d = _mm_loadu_si128(dst.as_ptr().add(i) as *const __m128i);
        let s_lo = _mm_and_si128(s, mask_0f);
        let s_hi = _mm_and_si128(_mm_srli_epi16(s, 4), mask_0f);
        let prod = _mm_xor_si128(
            _mm_shuffle_epi8(tbl_lo, s_lo),
            _mm_shuffle_epi8(tbl_hi, s_hi),
        );
        _mm_storeu_si128(dst.as_mut_ptr().add(i) as *mut __m128i, _mm_xor_si128(d, prod));
        i += 16;
    }
    if i < len {
        for (d, &s) in dst[i..len].iter_mut().zip(src[i..len].iter()) {
            *d ^= lo[(s & 0x0F) as usize] ^ hi[(s >> 4) as usize];
        }
    }
}

/// `dst[i] ^= gf_mul(src[i], coeff)`（ARM NEON `vqtbl1q_u8` / x86 SSSE3 `pshufb` SIMD 16 字节并行，零静态表体积膨胀）。
#[inline]
fn gf_mul_add_slice(dst: &mut [u8], src: &[u8], coeff: u8) {
    if coeff == 0 {
        return;
    }
    if coeff == 1 {
        for (d, &s) in dst.iter_mut().zip(src.iter()) {
            *d ^= s;
        }
        return;
    }
    #[cfg(target_arch = "aarch64")]
    {
        gf_mul_add_neon(dst, src, coeff);
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::is_x86_feature_detected!("ssse3") {
            unsafe {
                gf_mul_add_ssse3(dst, src, coeff);
            }
            return;
        }
        gf_mul_add_scalar(dst, src, coeff);
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86", target_arch = "x86_64")))]
    {
        gf_mul_add_scalar(dst, src, coeff);
    }
}

/// 单个编码/解码后的 FEC 分片。
#[derive(Debug, Clone)]
pub struct FecShard {
    pub index: usize,
    pub data: Vec<u8>,
}

/// 将任意字节块按 `shard_len` 切分为 `k` 个数据分片，并生成 `m` 个 Cauchy GF(256) 冗余分片。
pub fn fec_encode_block(
    payload: &[u8],
    max_shard_len: usize,
    redundancy_pct: u8,
) -> Result<(usize, usize, usize, Vec<Vec<u8>>)> {
    if payload.is_empty() || payload.len() > MAX_VIDEO_FRAME_BYTES {
        return Err(NnError::Protocol("FEC 输入帧大小非法".into()));
    }
    let min_shard_for_cap = payload.len().div_ceil(MAX_DATA_SHARDS);
    let shard_len = max_shard_len.max(min_shard_for_cap).max(16);
    let k = payload.len().div_ceil(shard_len);
    if k > MAX_DATA_SHARDS {
        return Err(NnError::Protocol("FEC 数据分片数超限".into()));
    }
    let m = if redundancy_pct == 0 {
        0
    } else {
        ((k * (redundancy_pct as usize)).div_ceil(100)).clamp(1, MAX_PARITY_SHARDS)
    };

    let mut shards = Vec::with_capacity(k + m);
    for i in 0..k {
        let start = i * shard_len;
        let end = (start + shard_len).min(payload.len());
        let mut s = vec![0u8; shard_len];
        s[..(end - start)].copy_from_slice(&payload[start..end]);
        shards.push(s);
    }

    for p in 0..m {
        let mut parity = vec![0u8; shard_len];
        for (col, data_shard) in shards.iter().take(k).enumerate() {
            let coeff = cauchy_coeff(k, p, col);
            gf_mul_add_slice(&mut parity, data_shard, coeff);
        }
        shards.push(parity);
    }

    Ok((k, m, shard_len, shards))
}

/// 从任意 `>= k` 个分片中 0-RTT 还原原始字节块（无丢包时零 GF(256) 矩阵求逆，直接零计算拼装）。
pub fn fec_decode_block(
    k: usize,
    m: usize,
    orig_len: usize,
    received: &[Option<Vec<u8>>],
) -> Result<Vec<u8>> {
    if k == 0 || k > MAX_DATA_SHARDS || received.len() < k + m {
        return Err(NnError::Protocol("FEC 解码参数非法".into()));
    }

    // 快速路径：全部 k 个系统数据分片均已到达 -> 零计算直接拼装！
    let all_data_present = (0..k).all(|i| received[i].is_some());
    if all_data_present {
        let mut out = Vec::with_capacity(orig_len);
        for item in received.iter().take(k) {
            let shard = item.as_ref().unwrap();
            let remain = orig_len.saturating_sub(out.len());
            if remain == 0 {
                break;
            }
            out.extend_from_slice(&shard[..shard.len().min(remain)]);
        }
        return Ok(out);
    }

    // 收集前 k 个可用分片及其对应的编码矩阵行，执行 GF(256) 高斯-约当消元原地还原
    let mut rows: Vec<(usize, &[u8])> = Vec::with_capacity(k);
    for (idx, opt) in received.iter().enumerate() {
        if let Some(ref buf) = opt {
            rows.push((idx, buf.as_slice()));
            if rows.len() == k {
                break;
            }
        }
    }
    if rows.len() < k {
        return Err(NnError::Protocol(format!(
            "FEC 可用分片不足: 收到 {} < 需要 {k}",
            rows.len()
        )));
    }
    let shard_len = rows[0].1.len();

    // 构造增广矩阵：左半 `k x k` 系数矩阵 + 右半 `k x shard_len` 数据矩阵
    let mut mat = vec![vec![0u8; k]; k];
    let mut rhs = vec![vec![0u8; shard_len]; k];
    for (r, &(shard_idx, data)) in rows.iter().enumerate() {
        if data.len() != shard_len {
            return Err(NnError::Protocol("FEC 分片长度不一致".into()));
        }
        rhs[r].copy_from_slice(data);
        if shard_idx < k {
            mat[r][shard_idx] = 1;
        } else {
            let p_row = shard_idx - k;
            for (col, cell) in mat[r].iter_mut().enumerate().take(k) {
                *cell = cauchy_coeff(k, p_row, col);
            }
        }
    }

    // Gauss-Jordan 消元至单位阵
    for col in 0..k {
        let pivot = (col..k)
            .find(|&r| mat[r][col] != 0)
            .ok_or_else(|| NnError::Protocol("FEC 矩阵奇异，无法还原".into()))?;
        if pivot != col {
            mat.swap(col, pivot);
            rhs.swap(col, pivot);
        }
        let inv = gf_inv(mat[col][col]);
        if inv != 1 {
            for v in &mut mat[col][col..k] {
                *v = gf_mul(*v, inv);
            }
            for v in &mut rhs[col] {
                *v = gf_mul(*v, inv);
            }
        }
        let pivot_mat_row = mat[col].clone();
        let pivot_rhs_row = rhs[col].clone();
        for r in 0..k {
            if r == col {
                continue;
            }
            let factor = mat[r][col];
            if factor != 0 {
                for c in col..k {
                    mat[r][c] ^= gf_mul(pivot_mat_row[c], factor);
                }
                gf_mul_add_slice(&mut rhs[r], &pivot_rhs_row, factor);
            }
        }
    }

    let mut out = Vec::with_capacity(orig_len);
    for shard in &rhs {
        let remain = orig_len.saturating_sub(out.len());
        if remain == 0 {
            break;
        }
        out.extend_from_slice(&shard[..shard.len().min(remain)]);
    }
    Ok(out)
}

/// 将一帧 `EncodedAccessUnit` 按指定 QUIC Datagram MTU 上限编码为 FEC 分片列表（直写分片包体，消除 `k` 次中间数据分片堆分配）。
pub fn encode_au_to_fec_datagrams_with_mtu(
    au: &EncodedAccessUnit,
    redundancy_pct: u8,
    max_datagram_bytes: usize,
) -> Result<Vec<Bytes>> {
    let payload = &au.payload;
    if payload.is_empty() || payload.len() > MAX_VIDEO_FRAME_BYTES {
        return Err(NnError::Protocol("FEC 输入帧大小非法".into()));
    }
    let max_shard = max_datagram_bytes
        .saturating_sub(FecShardHeader::WIRE_LEN)
        .clamp(64, DEFAULT_FEC_SHARD_BYTES);
    let min_shard_for_cap = payload.len().div_ceil(MAX_DATA_SHARDS);
    let shard_len = max_shard.max(min_shard_for_cap).max(16);
    let k = payload.len().div_ceil(shard_len);
    if k > MAX_DATA_SHARDS {
        return Err(NnError::Protocol("FEC 数据分片数超限".into()));
    }
    let m = if redundancy_pct == 0 {
        0
    } else {
        ((k * (redundancy_pct as usize)).div_ceil(100)).clamp(1, MAX_PARITY_SHARDS)
    };

    let codec_and_kind = FecShardHeader::pack_codec_kind(au.codec, au.kind);
    let make_hdr = |shard_idx: usize| FecShardHeader {
        window_epoch: au.window_epoch,
        geometry_epoch: au.geometry_epoch,
        segment_id: au.segment_id,
        frame_seq: au.frame_seq,
        pts_us: au.pts_us,
        orig_len: payload.len() as u32,
        codec_config_gen: au.codec_config_gen,
        coded_width: au.coded_width,
        coded_height: au.coded_height,
        visible_width: au.visible_width,
        visible_height: au.visible_height,
        shard_index: shard_idx as u8,
        data_shards: k as u8,
        parity_shards: m as u8,
        codec_and_kind,
    };

    let mut datagrams = Vec::with_capacity(k + m);

    // 1. 直接将原始负载切片封包为前 k 个系统数据 Datagram（省去 k 次中间 Vec 拷贝）
    for i in 0..k {
        let start = i * shard_len;
        let end = (start + shard_len).min(payload.len());
        let mut pkt = vec![0u8; FecShardHeader::WIRE_LEN + shard_len];
        pkt[..FecShardHeader::WIRE_LEN].copy_from_slice(&make_hdr(i).encode());
        pkt[FecShardHeader::WIRE_LEN..FecShardHeader::WIRE_LEN + (end - start)]
            .copy_from_slice(&payload[start..end]);
        datagrams.push(Bytes::from(pkt));
    }

    // 2. 使用 SIMD GF(256) 原地计算 m 个校验分片（直接写入各自 Datagram 载荷区）
    for p in 0..m {
        let mut pkt = vec![0u8; FecShardHeader::WIRE_LEN + shard_len];
        pkt[..FecShardHeader::WIRE_LEN].copy_from_slice(&make_hdr(k + p).encode());
        let parity_dst = &mut pkt[FecShardHeader::WIRE_LEN..];
        for col in 0..k {
            let start = col * shard_len;
            let end = (start + shard_len).min(payload.len());
            let coeff = cauchy_coeff(k, p, col);
            // 尾部填充零对 GF(256) 异或贡献为 0，仅需对有效切片 `[start..end]` 做 SIMD 乘加！
            gf_mul_add_slice(&mut parity_dst[..(end - start)], &payload[start..end], coeff);
        }
        datagrams.push(Bytes::from(pkt));
    }

    Ok(datagrams)
}

/// 将一帧 `EncodedAccessUnit` 编码为默认 MTU 下的 FEC Datagram 分片列表。
pub fn encode_au_to_fec_datagrams(
    au: &EncodedAccessUnit,
    redundancy_pct: u8,
) -> Result<Vec<Bytes>> {
    encode_au_to_fec_datagrams_with_mtu(
        au,
        redundancy_pct,
        FecShardHeader::WIRE_LEN + DEFAULT_FEC_SHARD_BYTES,
    )
}

struct InFlightFecFrame {
    hdr: FecShardHeader,
    shards: Vec<Option<Vec<u8>>>,
    received_count: usize,
    completed: bool,
}

/// 接收端有界内存 FEC 组帧器：收到任意 `k` 片即 0-RTT 还原出整帧，自动淘汰旧帧防止内存增长。
#[derive(Debug)]
pub struct FecFrameReassembler {
    max_inflight: usize,
    frames: HashMap<(u64, u64, u64), InFlightFecFrame>,
    order: VecDeque<(u64, u64, u64)>,
    pub recovered_frames: u64,
    pub recovered_with_parity: u64,
}

impl std::fmt::Debug for InFlightFecFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InFlightFecFrame")
            .field("frame_seq", &self.hdr.frame_seq)
            .field("received", &self.received_count)
            .field("k", &self.hdr.data_shards)
            .finish()
    }
}

impl Default for FecFrameReassembler {
    fn default() -> Self {
        Self::new(48)
    }
}

impl FecFrameReassembler {
    pub fn new(max_inflight: usize) -> Self {
        Self {
            max_inflight: max_inflight.max(4),
            frames: HashMap::new(),
            order: VecDeque::new(),
            recovered_frames: 0,
            recovered_with_parity: 0,
        }
    }

    /// 喂入一条 QUIC FEC Datagram；一旦凑齐 `k` 个分片立即返回还原出的完整帧字节与头部元数据。
    pub fn push_datagram(&mut self, raw: &[u8]) -> Result<Option<(FecShardHeader, Bytes)>> {
        let hdr = FecShardHeader::decode(raw)?;
        let shard_body = &raw[FecShardHeader::WIRE_LEN..];
        let key = (hdr.window_epoch, hdr.segment_id, hdr.frame_seq);
        let k = hdr.data_shards as usize;
        let m = hdr.parity_shards as usize;

        if !self.frames.contains_key(&key) {
            if self.frames.len() >= self.max_inflight {
                if let Some(oldest) = self.order.pop_front() {
                    self.frames.remove(&oldest);
                }
            }
            self.order.push_back(key);
            self.frames.insert(
                key,
                InFlightFecFrame {
                    hdr,
                    shards: vec![None; k + m],
                    received_count: 0,
                    completed: false,
                },
            );
        }

        let entry = self.frames.get_mut(&key).unwrap();
        if entry.completed {
            return Ok(None);
        }
        let expected = FecShardHeader {
            shard_index: hdr.shard_index,
            ..entry.hdr
        };
        if expected != hdr
            || shard_body.is_empty()
            || entry
                .shards
                .iter()
                .flatten()
                .next()
                .is_some_and(|s| s.len() != shard_body.len())
        {
            return Err(NnError::Protocol("同一帧的纠错分片元数据不一致".into()));
        }
        let idx = hdr.shard_index as usize;
        if idx >= entry.shards.len() {
            return Err(NnError::Protocol("FEC 分片索引越界".into()));
        }
        if entry.shards[idx].is_none() {
            entry.shards[idx] = Some(shard_body.to_vec());
            entry.received_count += 1;
        }
        if entry.received_count < k {
            return Ok(None);
        }

        let used_parity = (0..k).any(|i| entry.shards[i].is_none());
        let decoded = fec_decode_block(k, m, hdr.orig_len as usize, &entry.shards)?;
        entry.completed = true;
        entry.shards.clear();
        self.recovered_frames += 1;
        if used_parity {
            self.recovered_with_parity += 1;
        }
        Ok(Some((hdr, Bytes::from(decoded))))
    }

    /// 喂入一条 QUIC FEC Datagram，并在凑齐 `k` 片时直接输出完整的 `EncodedAccessUnit`。
    pub fn push_datagram_au(&mut self, raw: &[u8]) -> Result<Option<EncodedAccessUnit>> {
        let Some((hdr, payload)) = self.push_datagram(raw)? else {
            return Ok(None);
        };
        let (codec, kind) = FecShardHeader::unpack_codec_kind(hdr.codec_and_kind)?;
        Ok(Some(EncodedAccessUnit {
            window_epoch: hdr.window_epoch,
            geometry_epoch: hdr.geometry_epoch,
            codec_config_gen: hdr.codec_config_gen,
            segment_id: hdr.segment_id,
            frame_seq: hdr.frame_seq,
            pts_us: hdr.pts_us,
            codec,
            kind,
            coded_width: hdr.coded_width,
            coded_height: hdr.coded_height,
            visible_width: hdr.visible_width,
            visible_height: hdr.visible_height,
            payload,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gf256_rs_fec_recovers_random_and_burst_losses_with_zero_retransmit() {
        let orig: Vec<u8> = (0..22_345).map(|i| ((i * 73 + 19) & 0xFF) as u8).collect();
        let (k, m, _shard_len, shards) = fec_encode_block(&orig, 1080, 20).unwrap();
        assert_eq!(k, 21);
        assert!(m >= 4);

        // 1. 无丢包快速路径
        let all: Vec<Option<Vec<u8>>> = shards.iter().cloned().map(Some).collect();
        assert_eq!(fec_decode_block(k, m, orig.len(), &all).unwrap(), orig);

        // 2. 模拟连续突发丢失 4 个数据分片（下标 3, 4, 5, 6 全部丢失！）-> 0-RTT 原地数学还原
        let mut burst_lost = all.clone();
        for item in burst_lost.iter_mut().take(7).skip(3) {
            *item = None;
        }
        let recovered = fec_decode_block(k, m, orig.len(), &burst_lost).unwrap();
        assert_eq!(recovered, orig);

        // 3. 模拟丢首尾与混合数据+校验分片（共丢 m 个）
        let mut mixed_lost = all;
        mixed_lost[0] = None;
        mixed_lost[k - 1] = None;
        mixed_lost[k / 2] = None;
        mixed_lost[k] = None; // 连第一个校验包也丢了
        let recovered2 = fec_decode_block(k, m, orig.len(), &mixed_lost).unwrap();
        assert_eq!(recovered2, orig);
    }

    #[test]
    fn fec_reassembler_recovers_au_datagrams_under_20pct_drop() {
        let payload = Bytes::from((0..16_000).map(|i| (i & 0xFF) as u8).collect::<Vec<_>>());
        let au = EncodedAccessUnit {
            window_epoch: 9,
            geometry_epoch: 1,
            codec_config_gen: 1,
            segment_id: 2,
            frame_seq: 42,
            pts_us: 33_333,
            codec: VideoCodec::H264_8Bit,
            kind: FrameKind::IdrWithConfig,
            coded_width: 1920,
            coded_height: 1088,
            visible_width: 1920,
            visible_height: 1080,
            payload: payload.clone(),
        };
        let dgrams = encode_au_to_fec_datagrams(&au, 25).unwrap();
        // A reused frame number in another segment must not complete this assembly.
        let mut isolated = FecFrameReassembler::default();
        assert!(isolated.push_datagram(&dgrams[0]).unwrap().is_none());
        let mut changed = dgrams[1].to_vec();
        let mut h = FecShardHeader::decode(&changed).unwrap();
        h.codec_config_gen += 1;
        changed[..FecShardHeader::WIRE_LEN].copy_from_slice(&h.encode());
        assert!(isolated.push_datagram(&changed).is_err());
        h.segment_id += 1;
        changed[..FecShardHeader::WIRE_LEN].copy_from_slice(&h.encode());
        assert!(isolated.push_datagram(&changed).unwrap().is_none());
        assert_eq!(isolated.frames.len(), 2);
        let mut rx = FecFrameReassembler::default();
        let mut got = None;
        // 丢掉第 0、1、2 三个连续突发包
        for (i, d) in dgrams.iter().enumerate() {
            if i < 3 {
                continue;
            }
            if let Some((hdr, bytes)) = rx.push_datagram(d).unwrap() {
                assert_eq!(hdr.frame_seq, 42);
                got = Some(bytes);
                break;
            }
        }
        assert_eq!(got.unwrap(), payload);
        assert_eq!(rx.recovered_with_parity, 1);
    }

    #[test]
    fn simd_gf_mul_add_matches_reference_exhaustively_and_recovers_128kb_4k_frame() {
        // 1. 穷举校验全部 256×256 GF(256) 乘法及非对齐长度（含 NEON / SSSE3 向量边界 + 尾部标量）
        let src_all: Vec<u8> = (0u8..=255).collect();
        for coeff in 0u8..=255 {
            for len in [0usize, 1, 7, 15, 16, 17, 31, 32, 33, 256] {
                let mut simd_dst: Vec<u8> = (0..len).map(|i| ((i * 37 + 11) & 0xFF) as u8).collect();
                let mut ref_dst = simd_dst.clone();
                gf_mul_add_slice(&mut simd_dst, &src_all[..len], coeff);
                for (d, &s) in ref_dst.iter_mut().zip(src_all[..len].iter()) {
                    *d ^= gf_mul(s, coeff);
                }
                assert_eq!(simd_dst, ref_dst, "mismatch at coeff={coeff}, len={len}");
            }
        }

        // 2. 验证 128 KiB 4K 级大帧经 QUIC Datagram RS-FEC 15% 突发丢包 0-RTT 原地数学还原
        let payload = Bytes::from((0..131_072).map(|i| ((i * 131 + 7) & 0xFF) as u8).collect::<Vec<_>>());
        let au = EncodedAccessUnit {
            window_epoch: 12,
            geometry_epoch: 2,
            codec_config_gen: 1,
            segment_id: 5,
            frame_seq: 99,
            pts_us: 16_666,
            codec: VideoCodec::Hevc8BitMain,
            kind: FrameKind::Predicted,
            coded_width: 3840,
            coded_height: 2160,
            visible_width: 3840,
            visible_height: 2160,
            payload: payload.clone(),
        };
        let dgrams = encode_au_to_fec_datagrams(&au, 15).unwrap();
        assert!(dgrams.len() > 130);
        let mut rx = FecFrameReassembler::default();
        let mut recovered = None;
        // 丢掉连续 15 个数据分片（突发丢包）
        for (i, d) in dgrams.iter().enumerate() {
            if (20..35).contains(&i) {
                continue;
            }
            if let Some(frame) = rx.push_datagram_au(d).unwrap() {
                recovered = Some(frame);
                break;
            }
        }
        let rec = recovered.expect("128 KiB 4K 帧应完成 0-RTT RS-FEC 恢复");
        assert_eq!(rec.payload, payload);
        assert_eq!(rx.recovered_with_parity, 1);
    }
}
