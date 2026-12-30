//! MFT 可以把参数集与首个图像分开输出。传输层必须从带配置的随机访问帧开启新段。
use crate::types::WinCodecKind;
use std::time::{Duration, Instant};

/// 重复关键帧请求不能推迟硬件故障的回退截止时间。
#[derive(Default)]
pub(crate) struct KeyframeWait(Option<Instant>);

impl KeyframeWait {
    pub fn request(&mut self, now: Instant) {
        self.0.get_or_insert(now);
    }

    pub fn received(&mut self) {
        self.0 = None;
    }

    pub fn retry_due(&self, now: Instant, last_submit: Instant) -> bool {
        self.0.is_some() && now.duration_since(last_submit) >= Duration::from_millis(80)
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.0.map(|t| t + Duration::from_millis(900))
    }

    pub fn expired(&self, now: Instant) -> bool {
        self.deadline().is_some_and(|limit| now >= limit)
    }
}

const START: &[u8] = &[0, 0, 0, 1];
const MAX_PARAMETER_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct EncoderStream {
    vps: Vec<u8>,
    sps: Vec<u8>,
    pps: Vec<u8>,
}

impl EncoderStream {
    /// 来自当前输出类型 MF_MT_MPEG_SEQUENCE_HEADER 的 Annex-B 参数集。
    pub fn configure(&mut self, codec: WinCodecKind, data: &[u8]) {
        self.inspect(codec, data);
    }

    fn inspect(&mut self, codec: WinCodecKind, data: &[u8]) -> (bool, bool, u8) {
        let (mut picture, mut key, mut present) = (false, false, 0);
        let mut rest = data;
        while let Some(nal) = next_nal(&mut rest) {
            let Some(&header) = nal.first() else { continue };
            let (dest, bit) = if !codec.is_hevc() {
                match header & 31 {
                    7 => (&mut self.sps, 2),
                    8 => (&mut self.pps, 4),
                    t => {
                        picture |= (1..=5).contains(&t);
                        key |= t == 5 && nal.len() >= 2;
                        continue;
                    }
                }
            } else {
                match (header >> 1) & 63 {
                    32 => (&mut self.vps, 1),
                    33 => (&mut self.sps, 2),
                    34 => (&mut self.pps, 4),
                    t => {
                        picture |= t <= 31;
                        // Only IDR_W_RADL / IDR_N_LP certify the new reference chain.
                        // A CRA picture can be followed by leading pictures.
                        key |= matches!(t, 19 | 20) && nal.len() >= 3;
                        continue;
                    }
                }
            };
            if nal.len() > 1 && nal.len() <= MAX_PARAMETER_BYTES {
                dest.clear();
                dest.extend_from_slice(START);
                dest.extend_from_slice(nal);
                present |= bit;
            }
        }
        (picture, key, present)
    }

    pub fn packet(
        &mut self,
        codec: WinCodecKind,
        mut bytes: Vec<u8>,
    ) -> Result<Option<(bool, Vec<u8>)>, String> {
        if !bytes.starts_with(START) && !bytes.starts_with(&[0, 0, 1]) {
            // 部分驱动按大端 4 字节长度分隔 NAL。只接受整包合法的长度序列。
            let mut rest = bytes.as_mut_slice();
            while !rest.is_empty() {
                let Some((len, payload)) = rest.split_at_mut_checked(4) else {
                    return Err("MFT 输出 NAL 长度字段不完整".into());
                };
                let size = u32::from_be_bytes(len[..].try_into().unwrap()) as usize;
                if size == 0 || size > payload.len() {
                    return Err("MFT 输出 NAL 长度无效".into());
                }
                len.copy_from_slice(START);
                rest = &mut payload[size..];
            }
        }
        let (picture, key, present) = self.inspect(codec, &bytes);
        if !picture {
            return Ok(None);
        }
        let hevc = codec.is_hevc();
        if key && present != if hevc { 7 } else { 6 } {
            if self.sps.is_empty() || self.pps.is_empty() || (hevc && self.vps.is_empty()) {
                return Err("MFT 关键帧缺少解码参数集".into());
            }
            let mut prefix =
                Vec::with_capacity(self.vps.len() + self.sps.len() + self.pps.len() + bytes.len());
            // 即便当帧只带部分参数，也要保持 VPS/SPS/PPS 顺序。
            prefix.extend_from_slice(&self.vps);
            prefix.extend_from_slice(&self.sps);
            prefix.extend_from_slice(&self.pps);
            prefix.extend_from_slice(&bytes);
            bytes = prefix;
        }
        Ok(Some((key, bytes)))
    }
}

fn next_nal<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let data = rest
        .strip_prefix(START)
        .or_else(|| rest.strip_prefix(&[0, 0, 1]))?;
    let end = data
        .windows(3)
        .position(|p| p == [0, 0, 1])
        .map_or(data.len(), |i| {
            if i > 0 && data[i - 1] == 0 {
                i - 1
            } else {
                i
            }
        });
    *rest = &data[end..];
    Some(&data[..end])
}

/// 从真实 HEVC Annex-B 码流的 SPS NALU 中解析出的关键档位与 VUI 色彩属性，
/// 用于阶段 2（Main10 + BT.2020 PQ）与阶段 3A/3B（RExt 4:4:4 8/10-bit）首帧与流重协商后的失败关闭核验。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HevcSpsInfo {
    pub profile_idc: u8,
    pub tier_flag: u8,
    pub level_idc: u8,
    pub chroma_format_idc: u8,
    pub bit_depth_luma: u8,
    pub bit_depth_chroma: u8,
    pub coded_width: u32,
    pub coded_height: u32,
    pub vui_present: bool,
    pub video_full_range_flag: Option<bool>,
    pub colour_primaries: Option<u8>,
    pub transfer_characteristics: Option<u8>,
    pub matrix_coeffs: Option<u8>,
}

impl HevcSpsInfo {
    /// 校验该 SPS 是否匹配目标编码档位与色彩空间（用于首帧 IDR 与流重协商后失败关闭）。
    pub fn matches_target(&self, codec: WinCodecKind, color: crate::types::WinColorSpace) -> bool {
        let codec_ok = match codec {
            WinCodecKind::H264 => false,
            WinCodecKind::Hevc => {
                (self.profile_idc == 1 || self.profile_idc == 2)
                    && self.chroma_format_idc == 1
                    && self.bit_depth_luma == 8
            }
            WinCodecKind::Hevc10BitMain10 => {
                self.profile_idc == 2
                    && self.chroma_format_idc == 1
                    && self.bit_depth_luma == 10
                    && self.bit_depth_chroma == 10
            }
            WinCodecKind::Hevc8Bit444 => {
                self.profile_idc == 4
                    && self.chroma_format_idc == 3
                    && self.bit_depth_luma == 8
                    && self.bit_depth_chroma == 8
            }
            WinCodecKind::Hevc10Bit444 => {
                self.profile_idc == 4
                    && self.chroma_format_idc == 3
                    && self.bit_depth_luma == 10
                    && self.bit_depth_chroma == 10
            }
        };
        if !codec_ok {
            return false;
        }
        match color {
            crate::types::WinColorSpace::SdrBt709 => true,
            crate::types::WinColorSpace::Hdr10PqBt2020 => {
                self.vui_present
                    && self.colour_primaries == Some(9)
                    && self.transfer_characteristics == Some(16)
                    && self.matrix_coeffs == Some(9)
                    && self.video_full_range_flag != Some(true)
            }
        }
    }
}

/// 扫描 Annex-B 码流中的首个 HEVC SPS（NAL type 33）并解析核心字段与 VUI。
pub fn parse_hevc_sps_from_annex_b(annex_b: &[u8]) -> Option<HevcSpsInfo> {
    let mut rest = annex_b;
    while let Some(nal) = next_nal(&mut rest) {
        if nal.len() < 4 {
            continue;
        }
        let nal_type = (nal[0] >> 1) & 0x3F;
        if nal_type == 33 {
            if let Some(info) = parse_hevc_sps_nalu(nal) {
                return Some(info);
            }
        }
    }
    None
}

fn strip_emulation_prevention(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut zeros = 0u8;
    for &b in raw {
        if zeros >= 2 && b == 0x03 {
            zeros = 0;
            continue;
        }
        out.push(b);
        if b == 0x00 {
            zeros = zeros.saturating_add(1);
        } else {
            zeros = 0;
        }
    }
    out
}

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Option<u32> {
        let byte_idx = self.bit_pos / 8;
        if byte_idx >= self.data.len() {
            return None;
        }
        let shift = 7 - (self.bit_pos % 8);
        self.bit_pos += 1;
        Some(((self.data[byte_idx] >> shift) & 1) as u32)
    }

    fn read_bits(&mut self, n: usize) -> Option<u32> {
        if n > 32 {
            return None;
        }
        let mut val = 0u32;
        for _ in 0..n {
            val = (val << 1) | self.read_bit()?;
        }
        Some(val)
    }

    fn skip_bits(&mut self, n: usize) -> Option<()> {
        if self.bit_pos.checked_add(n)? > self.data.len() * 8 {
            return None;
        }
        self.bit_pos += n;
        Some(())
    }

    fn read_ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        let suffix = self.read_bits(zeros)?;
        ((1u32).checked_shl(zeros as u32)? - 1).checked_add(suffix)
    }

    fn read_se(&mut self) -> Option<i32> {
        let code = self.read_ue()?;
        let mag = code.div_ceil(2) as i32;
        Some(if code % 2 == 1 { mag } else { -mag })
    }
}

fn parse_hevc_sps_nalu(nal: &[u8]) -> Option<HevcSpsInfo> {
    if nal.len() < 4 {
        return None;
    }
    let rbsp = strip_emulation_prevention(&nal[2..]);
    let mut br = BitReader::new(&rbsp);
    let _vps_id = br.read_bits(4)?;
    let max_sub_layers_minus1 = br.read_bits(3)? as usize;
    let _temporal_id_nesting = br.read_bit()?;

    // profile_tier_level(1, max_sub_layers_minus1)
    let _general_profile_space = br.read_bits(2)?;
    let tier_flag = br.read_bit()? as u8;
    let profile_idc = br.read_bits(5)? as u8;
    br.skip_bits(32)?; // general_profile_compatibility_flag[32]
    br.skip_bits(48)?; // 4 constraint flags + 44 reserved/constraint bits
    let level_idc = br.read_bits(8)? as u8;

    let mut sub_profile_present = [false; 8];
    let mut sub_level_present = [false; 8];
    for i in 0..max_sub_layers_minus1.min(7) {
        sub_profile_present[i] = br.read_bit()? != 0;
        sub_level_present[i] = br.read_bit()? != 0;
    }
    if max_sub_layers_minus1 > 0 {
        for _ in max_sub_layers_minus1..8 {
            br.skip_bits(2)?;
        }
    }
    for i in 0..max_sub_layers_minus1.min(7) {
        if sub_profile_present[i] {
            br.skip_bits(88)?;
        }
        if sub_level_present[i] {
            br.skip_bits(8)?;
        }
    }

    let _sps_id = br.read_ue()?;
    let chroma_format_idc = br.read_ue()? as u8;
    if chroma_format_idc == 3 {
        let _separate_colour_plane_flag = br.read_bit()?;
    }
    let coded_width = br.read_ue()?;
    let coded_height = br.read_ue()?;
    if br.read_bit()? != 0 {
        // conformance_window_flag
        for _ in 0..4 {
            let _ = br.read_ue()?;
        }
    }
    let bit_depth_luma = (br.read_ue()? + 8) as u8;
    let bit_depth_chroma = (br.read_ue()? + 8) as u8;
    let log2_max_poc_lsb_minus4 = br.read_ue()? as usize;

    let sub_layer_ordering = br.read_bit()? != 0;
    let start_layer = if sub_layer_ordering {
        0
    } else {
        max_sub_layers_minus1
    };
    for _ in start_layer..=max_sub_layers_minus1 {
        let _ = br.read_ue()?;
        let _ = br.read_ue()?;
        let _ = br.read_ue()?;
    }
    for _ in 0..6 {
        let _ = br.read_ue()?;
    }

    // scaling_list_enabled_flag
    if br.read_bit()? != 0 && br.read_bit()? != 0 {
        for size_id in 0..4usize {
            let step = if size_id == 3 { 3 } else { 1 };
            let mut matrix_id = 0usize;
            while matrix_id < 6 {
                if br.read_bit()? == 0 {
                    let _ = br.read_ue()?;
                } else {
                    let coef_num = 64usize.min(1usize << (4 + (size_id << 1)));
                    if size_id > 1 {
                        let _ = br.read_se()?;
                    }
                    for _ in 0..coef_num {
                        let _ = br.read_se()?;
                    }
                }
                matrix_id += step;
            }
        }
    }

    let _amp_enabled = br.read_bit()?;
    let _sao_enabled = br.read_bit()?;
    if br.read_bit()? != 0 {
        // pcm_enabled_flag
        br.skip_bits(8)?;
        let _ = br.read_ue()?;
        let _ = br.read_ue()?;
        let _ = br.read_bit()?;
    }

    // short_term_ref_pic_sets
    let num_st_rps = br.read_ue()? as usize;
    if num_st_rps > 64 {
        return None;
    }
    let mut num_delta_pocs = Vec::with_capacity(num_st_rps);
    for st_idx in 0..num_st_rps {
        let inter_pred = if st_idx != 0 { br.read_bit()? != 0 } else { false };
        if inter_pred {
            let _delta_rps_sign = br.read_bit()?;
            let _abs_delta_rps_minus1 = br.read_ue()?;
            let ref_count = num_delta_pocs[st_idx - 1];
            let mut count = 0usize;
            for _ in 0..=ref_count {
                let used = br.read_bit()? != 0;
                let use_delta = if !used { br.read_bit()? != 0 } else { true };
                if used || use_delta {
                    count += 1;
                }
            }
            num_delta_pocs.push(count);
        } else {
            let num_neg = br.read_ue()? as usize;
            let num_pos = br.read_ue()? as usize;
            for _ in 0..num_neg {
                let _ = br.read_ue()?;
                let _ = br.read_bit()?;
            }
            for _ in 0..num_pos {
                let _ = br.read_ue()?;
                let _ = br.read_bit()?;
            }
            num_delta_pocs.push(num_neg + num_pos);
        }
    }

    if br.read_bit()? != 0 {
        // long_term_ref_pics_present_flag
        let num_lt = br.read_ue()? as usize;
        for _ in 0..num_lt {
            br.skip_bits(log2_max_poc_lsb_minus4 + 4)?;
            let _ = br.read_bit()?;
        }
    }

    let _temporal_mvp = br.read_bit()?;
    let _strong_intra_smoothing = br.read_bit()?;
    let vui_present = br.read_bit()? != 0;

    let mut video_full_range_flag = None;
    let mut colour_primaries = None;
    let mut transfer_characteristics = None;
    let mut matrix_coeffs = None;

    if vui_present {
        if br.read_bit()? != 0 {
            let aspect_ratio_idc = br.read_bits(8)?;
            if aspect_ratio_idc == 255 {
                br.skip_bits(32)?;
            }
        }
        if br.read_bit()? != 0 {
            let _overscan_appropriate = br.read_bit()?;
        }
        if br.read_bit()? != 0 {
            // video_signal_type_present_flag
            let _video_format = br.read_bits(3)?;
            video_full_range_flag = Some(br.read_bit()? != 0);
            if br.read_bit()? != 0 {
                // colour_description_present_flag
                colour_primaries = Some(br.read_bits(8)? as u8);
                transfer_characteristics = Some(br.read_bits(8)? as u8);
                matrix_coeffs = Some(br.read_bits(8)? as u8);
            }
        }
    }

    Some(HevcSpsInfo {
        profile_idc,
        tier_flag,
        level_idc,
        chroma_format_idc,
        bit_depth_luma,
        bit_depth_chroma,
        coded_width,
        coded_height,
        vui_present,
        video_full_range_flag,
        colour_primaries,
        transfer_characteristics,
        matrix_coeffs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use WinCodecKind::{Hevc, H264};

    #[test]
    fn static_source_retries_until_idr_or_deadline() {
        let now = Instant::now();
        let mut wait = KeyframeWait::default();
        wait.request(now);
        assert!(!wait.retry_due(now, now));
        assert!(wait.retry_due(now + Duration::from_millis(100), now));
        wait.request(now + Duration::from_millis(800));
        assert!(wait.expired(now + Duration::from_millis(901)));
        wait.received();
        assert!(!wait.expired(now + Duration::from_secs(10)));
        assert!(!wait.retry_due(now + Duration::from_secs(10), now));
    }

    const CONFIG: &[u8] = &[0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xa1];
    const KEY: &[u8] = &[0, 0, 1, 0x65, 0x88];

    #[test]
    fn config_alone_never_opens_a_segment() {
        let mut stream = EncoderStream::default();
        assert_eq!(stream.packet(H264, CONFIG.to_vec()).unwrap(), None);
        let full = [CONFIG, KEY].concat();
        assert_eq!(
            stream.packet(H264, KEY.to_vec()).unwrap(),
            Some((true, full.clone()))
        );
        assert_eq!(
            stream.packet(H264, full.clone()).unwrap(),
            Some((true, full))
        );
    }

    #[test]
    fn new_transform_needs_its_own_header() {
        let mut stream = EncoderStream::default();
        assert!(stream.packet(H264, KEY.to_vec()).is_err());
        stream.configure(H264, CONFIG);
        let length_prefixed = vec![0, 0, 0, 2, 0x65, 0x88];
        let (key, packet) = stream.packet(H264, length_prefixed).unwrap().unwrap();
        assert!(key && packet.starts_with(CONFIG) && packet.ends_with(&[0, 0, 0, 1, 0x65, 0x88]));
        let delta = vec![0, 0, 1, 0x41, 0x88];
        assert_eq!(
            stream.packet(H264, delta.clone()).unwrap(),
            Some((false, delta))
        );
        assert!(stream.packet(H264, vec![0, 0, 0, 9, 0x65]).is_err());
    }

    #[test]
    fn hevc_requires_vps_sps_pps_and_random_access_picture() {
        let mut stream = EncoderStream::default();
        let header = [0, 0, 1, 64, 1, 0, 0, 1, 66, 1, 0, 0, 1, 68, 1];
        assert_eq!(stream.packet(Hevc, header.to_vec()).unwrap(), None);
        let (key, frame) = stream
            .packet(Hevc, vec![0, 0, 1, 38, 1, 42])
            .unwrap()
            .unwrap();
        assert!(key && frame.starts_with(&[0, 0, 0, 1, 64, 1]));
        let cra = stream
            .packet(Hevc, vec![0, 0, 1, 42, 1, 42])
            .unwrap()
            .unwrap();
        assert!(!cra.0);
    }

    struct BitWriter {
        bytes: Vec<u8>,
        cur: u8,
        bits: u8,
    }

    impl BitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                cur: 0,
                bits: 0,
            }
        }
        fn put_bits(&mut self, val: u32, n: usize) {
            for i in (0..n).rev() {
                self.cur = (self.cur << 1) | (((val >> i) & 1) as u8);
                self.bits += 1;
                if self.bits == 8 {
                    self.bytes.push(self.cur);
                    self.cur = 0;
                    self.bits = 0;
                }
            }
        }
        fn put_ue(&mut self, val: u32) {
            let code = val + 1;
            let len = 32 - code.leading_zeros() as usize;
            self.put_bits(0, len - 1);
            self.put_bits(code, len);
        }
        fn finish(mut self) -> Vec<u8> {
            if self.bits > 0 {
                self.cur <<= 8 - self.bits;
                self.bytes.push(self.cur);
            }
            self.bytes
        }
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn build_test_hevc_sps(
        profile_idc: u8,
        tier_flag: u8,
        level_idc: u8,
        chroma_format_idc: u8,
        bit_depth: u8,
        w: u32,
        h: u32,
        vui: Option<(bool, Option<(u8, u8, u8)>)>,
    ) -> Vec<u8> {
        let mut bw = BitWriter::new();
        bw.put_bits(0, 4); // vps_id
        bw.put_bits(0, 3); // max_sub_layers_minus1
        bw.put_bits(1, 1); // temporal_id_nesting
        bw.put_bits(0, 2); // profile_space
        bw.put_bits(u32::from(tier_flag), 1);
        bw.put_bits(u32::from(profile_idc), 5);
        bw.put_bits(0, 32); // compat flags
        bw.put_bits(0, 24);
        bw.put_bits(0, 24); // 48 constraint/reserved bits
        bw.put_bits(u32::from(level_idc), 8);
        bw.put_ue(0); // sps_id
        bw.put_ue(u32::from(chroma_format_idc));
        if chroma_format_idc == 3 {
            bw.put_bits(0, 1);
        }
        bw.put_ue(w);
        bw.put_ue(h);
        bw.put_bits(0, 1); // conformance_window_flag
        bw.put_ue(u32::from(bit_depth - 8));
        bw.put_ue(u32::from(bit_depth - 8));
        bw.put_ue(4); // log2_max_poc_lsb_minus4
        bw.put_bits(0, 1); // sub_layer_ordering
        bw.put_ue(1);
        bw.put_ue(0);
        bw.put_ue(0);
        for _ in 0..6 {
            bw.put_ue(0);
        }
        bw.put_bits(0, 1); // scaling_list_enabled
        bw.put_bits(1, 1); // amp
        bw.put_bits(1, 1); // sao
        bw.put_bits(0, 1); // pcm
        bw.put_ue(0); // num_short_term_ref_pic_sets
        bw.put_bits(0, 1); // long_term_ref_pics
        bw.put_bits(1, 1); // temporal_mvp
        bw.put_bits(1, 1); // strong_intra_smoothing
        if let Some((full_range, colour)) = vui {
            bw.put_bits(1, 1); // vui_present
            bw.put_bits(0, 1); // aspect_ratio
            bw.put_bits(0, 1); // overscan
            bw.put_bits(1, 1); // video_signal_type_present
            bw.put_bits(5, 3); // video_format
            bw.put_bits(u32::from(full_range), 1);
            if let Some((p, t, m)) = colour {
                bw.put_bits(1, 1);
                bw.put_bits(u32::from(p), 8);
                bw.put_bits(u32::from(t), 8);
                bw.put_bits(u32::from(m), 8);
            } else {
                bw.put_bits(0, 1);
            }
        } else {
            bw.put_bits(0, 1);
        }
        let rbsp = bw.finish();
        // Add emulation prevention bytes + Annex-B start code + SPS NAL header (type 33 -> 0x42, 0x01)
        let mut out = vec![0, 0, 0, 1, 0x42, 0x01];
        let mut zeros = 0u8;
        for b in rbsp {
            if zeros >= 2 && b <= 3 {
                out.push(0x03);
                zeros = 0;
            }
            out.push(b);
            zeros = if b == 0 { zeros.saturating_add(1) } else { 0 };
        }
        out
    }

    #[test]
    fn hevc_sps_parser_verifies_main10_hdr_and_rext_444_profiles_and_vui() {
        let main10_hdr = build_test_hevc_sps(
            2,
            1,
            183,
            1,
            10,
            3840,
            2160,
            Some((false, Some((9, 16, 9)))),
        );
        let parsed = parse_hevc_sps_from_annex_b(&main10_hdr).expect("Main10 SPS");
        assert_eq!(parsed.profile_idc, 2);
        assert_eq!(parsed.tier_flag, 1);
        assert_eq!(parsed.level_idc, 183);
        assert_eq!(parsed.chroma_format_idc, 1);
        assert_eq!(parsed.bit_depth_luma, 10);
        assert_eq!(parsed.coded_width, 3840);
        assert_eq!(parsed.coded_height, 2160);
        assert_eq!(parsed.video_full_range_flag, Some(false));
        assert_eq!(parsed.colour_primaries, Some(9));
        assert_eq!(parsed.transfer_characteristics, Some(16));
        assert_eq!(parsed.matrix_coeffs, Some(9));
        assert!(parsed.matches_target(
            WinCodecKind::Hevc10BitMain10,
            crate::types::WinColorSpace::Hdr10PqBt2020
        ));

        // 缺失 colour_description 时必须拒绝 HDR10
        let main10_no_vui = build_test_hevc_sps(2, 1, 153, 1, 10, 3840, 2160, Some((false, None)));
        let parsed_no_vui = parse_hevc_sps_from_annex_b(&main10_no_vui).expect("Main10 no VUI");
        assert!(!parsed_no_vui.matches_target(
            WinCodecKind::Hevc10BitMain10,
            crate::types::WinColorSpace::Hdr10PqBt2020
        ));

        // RExt 10-bit 4:4:4 HDR10
        let rext10 = build_test_hevc_sps(
            4,
            1,
            186,
            3,
            10,
            3840,
            2160,
            Some((false, Some((9, 16, 9)))),
        );
        let parsed_rext10 = parse_hevc_sps_from_annex_b(&rext10).expect("RExt10 SPS");
        assert!(parsed_rext10.matches_target(
            WinCodecKind::Hevc10Bit444,
            crate::types::WinColorSpace::Hdr10PqBt2020
        ));
        assert!(!parsed_rext10.matches_target(
            WinCodecKind::Hevc8Bit444,
            crate::types::WinColorSpace::SdrBt709
        ));
    }
}
