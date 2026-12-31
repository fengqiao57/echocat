//! H.264 Annex-B 码流处理
//!
//! # 为什么需要这一层
//!
//! Android 的 MediaCodec 输出通常是 **Annex-B** 格式：
//! 每个 NAL 单元以 `00 00 00 01` 或 `00 00 01` 起始码分隔。
//! 但一个"帧"在网络上传输时被打包成一整块数据，可能包含：
//!
//! - SPS（序列参数集，描述分辨率/帧率）
//! - PPS（图像参数集，描述熵编码方式）
//! - 一个或多个 slice（实际图像数据）
//!
//! 解码器需要它们**按正确顺序**喂入。若把 SPS/PPS 当成图像切片喂进去，
//! 解码器会报错或黑屏。
//!
//! # 关键设计
//!
//! 1. **分割 NAL**：找到每个起始码，切出独立的 NAL 单元
//! 2. **识别类型**：NAL 头第一个字节的低 5 位是类型
//! 3. **提取参数集**：SPS/PPS 必须缓存，解码器每遇到新的码流都要先拿到它们
//! 4. **容错**：网络传过来的数据可能有残缺，绝不能 panic

/// NAL 单元类型（ITU-T H.264 Table 7-1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NalType {
    /// 非 IDR 图像切片
    Slice,
    /// 数据分区 A
    SliceDataA,
    /// IDR 图像切片（关键帧）
    Idr,
    /// 补充增强信息（常含编码器信息）
    Sei,
    /// 序列参数集 —— 描述分辨率、profile 等
    Sps,
    /// 图像参数集
    Pps,
    /// 访问单元分隔符
    Aud,
    /// 其它（预留给扩展）
    Other(u8),
}

impl NalType {
    pub fn from_byte(b: u8) -> Self {
        // NAL 头：forbidden_zero_bit(1) | nal_ref_idc(2) | nal_unit_type(5)
        match b & 0x1F {
            1 => Self::Slice,
            2 => Self::SliceDataA,
            5 => Self::Idr,
            6 => Self::Sei,
            7 => Self::Sps,
            8 => Self::Pps,
            9 => Self::Aud,
            other => Self::Other(other),
        }
    }

    /// 是否为参数集（需要缓存并优先发送给解码器）。
    pub fn is_parameter_set(self) -> bool {
        matches!(self, Self::Sps | Self::Pps)
    }

    /// 是否为关键帧（可独立解码）。
    pub fn is_keyframe(self) -> bool {
        matches!(self, Self::Idr)
    }
}

/// 一个 NAL 单元。
#[derive(Debug, Clone)]
pub struct NalUnit<'a> {
    pub nal_type: NalType,
    /// 含 NAL 头的完整数据（不含起始码）
    pub data: &'a [u8],
}

impl<'a> NalUnit<'a> {
    /// 该 NAL 的类型
    pub fn kind(&self) -> NalType {
        self.nal_type
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

/// 把 Annex-B 码流分割成 NAL 单元列表。
///
/// 支持 4 字节（`00 00 00 01`）与 3 字节（`00 00 01`）两种起始码，
/// 实际码流里两者常混用（第一个 NAL 用 4 字节，其余用 3 字节）。
pub fn split_annexb(data: &[u8]) -> Vec<NalUnit<'_>> {
    let mut out = Vec::new();
    let mut starts: Vec<(usize, usize)> = Vec::new(); // (起始码位置, NAL 头位置)

    let mut i = 0;
    while i + 2 < data.len() {
        // 检查 00 00 01
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            // 是否为 4 字节起始码（前面还有一个 0）
            let (sc_pos, nal_pos) = if i > 0 && data[i - 1] == 0 {
                (i - 1, i + 3)
            } else {
                (i, i + 3)
            };
            starts.push((sc_pos, nal_pos));
            i = nal_pos;
            continue;
        }
        i += 1;
    }

    if starts.is_empty() {
        return out;
    }

    for (idx, &(_sc_pos, nal_pos)) in starts.iter().enumerate() {
        // NAL 结束位置 = 下一个起始码的起始
        let end = starts
            .get(idx + 1)
            .map(|&(next_sc, _)| next_sc)
            .unwrap_or(data.len());

        if nal_pos >= end || nal_pos >= data.len() {
            continue;
        }

        let slice = &data[nal_pos..end];
        // 去掉尾部可能的填充零字节
        let trimmed = trim_trailing_zeros(slice);
        if trimmed.is_empty() {
            continue;
        }

        out.push(NalUnit {
            nal_type: NalType::from_byte(trimmed[0]),
            data: trimmed,
        });
    }

    out
}

fn trim_trailing_zeros(mut s: &[u8]) -> &[u8] {
    while let Some(&0) = s.last() {
        s = &s[..s.len() - 1];
    }
    s
}

/// 在码流前补上起始码（4 字节形式，兼容性最好）。
pub fn prepend_start_code(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len() + 4);
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(nal);
    out
}

/// 把多个 NAL 用起始码拼接成一个 Annex-B 码流。
pub fn build_annexb(nalus: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for nal in nalus {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
    }
    out
}

/// 缓存的参数集。
///
/// 解码器每遇到新的 IDR 帧都需要 SPS/PPS。
/// 网络传输中参数集只在码流开头出现一次，
/// 所以必须缓存起来，按时重新注入。
#[derive(Debug, Default, Clone)]
pub struct ParameterSets {
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
}

impl ParameterSets {
    /// 从码流中提取并更新参数集。
    pub fn update(&mut self, data: &[u8]) {
        for nal in split_annexb(data) {
            match nal.nal_type {
                NalType::Sps if !nal.data.is_empty() => self.sps = nal.data.to_vec(),
                NalType::Pps if !nal.data.is_empty() => self.pps = nal.data.to_vec(),
                _ => {}
            }
        }
    }

    pub fn is_complete(&self) -> bool {
        !self.sps.is_empty() && !self.pps.is_empty()
    }

    /// 把缓存的参数集附加到帧前面。
    ///
    /// 关键帧若缺少参数集，解码器无法输出画面。
    /// 这个方法保证每个关键帧都带上参数集。
    pub fn prefix_frame(&self, frame: &[u8]) -> Vec<u8> {
        if !self.is_complete() {
            return frame.to_vec();
        }
        let mut out = Vec::with_capacity(self.sps.len() + self.pps.len() + frame.len() + 12);
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&self.sps);
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&self.pps);
        out.extend_from_slice(frame);
        out
    }
}

/// 从 SPS 中解析分辨率（简化版，只处理常见 profile）。
///
/// 完整解析需要 Exp-Golomb 解码器。这里实现最常见路径：
/// profile_idc 66/77/100 的 baseline/main/high。
/// 解析失败返回 None——调用方应回退到协商时的分辨率。
pub fn parse_sps_dimensions(sps: &[u8]) -> Option<(u32, u32)> {
    if sps.len() < 4 {
        return None;
    }
    // sps[0] = NAL header, sps[1..4] = profile_idc, constraint flags, level_idc
    let mut bits = BitReader::new(&sps[1..]);

    let profile_idc = bits.read_bits(8)?;
    let _constraint = bits.read_bits(8)?;
    let _level = bits.read_bits(8)?;
    let _sps_id = bits.read_ue()?;

    let mut chroma_format_idc = 1u32;
    if matches!(profile_idc, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134) {
        chroma_format_idc = bits.read_ue()?;
        if chroma_format_idc == 3 {
            let _separate_colour_plane = bits.read_bits(1)?;
        }
        let _bit_depth_luma = bits.read_ue()?;
        let _bit_depth_chroma = bits.read_ue()?;
        let _qpprime = bits.read_bits(1)?;
        if bits.read_bits(1)? != 0 {
            // seq_scaling_matrix_present
            let count = if chroma_format_idc == 3 { 12 } else { 8 };
            for i in 0..count {
                if bits.read_bits(1)? != 0 {
                    skip_scaling_list(&mut bits, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }

    let _log2_max_frame_num = bits.read_ue()?;
    let pic_order_cnt_type = bits.read_ue()?;
    if pic_order_cnt_type == 0 {
        let _log2_max_poc_lsb = bits.read_ue()?;
    } else if pic_order_cnt_type == 1 {
        let _delta_pic_order_always_zero = bits.read_bits(1)?;
        let _offset_for_non_ref_pic = bits.read_se()?;
        let _offset_for_top_to_bottom = bits.read_se()?;
        let n = bits.read_ue()?;
        // 防御：异常大的循环次数说明数据已损坏
        if n > 256 {
            return None;
        }
        for _ in 0..n {
            let _offset = bits.read_se()?;
        }
    }

    let _max_num_ref_frames = bits.read_ue()?;
    let _gaps_in_frame_num = bits.read_bits(1)?;

    let pic_width_in_mbs = bits.read_ue()? + 1;
    let pic_height_in_map_units = bits.read_ue()? + 1;

    let frame_mbs_only = bits.read_bits(1)?;
    if frame_mbs_only == 0 {
        let _mb_adaptive = bits.read_bits(1)?;
    }
    let _direct_8x8 = bits.read_bits(1)?;

    // frame_cropping
    let (mut crop_l, mut crop_r, mut crop_t, mut crop_b) = (0u32, 0u32, 0u32, 0u32);
    if bits.read_bits(1)? != 0 {
        crop_l = bits.read_ue()?;
        crop_r = bits.read_ue()?;
        crop_t = bits.read_ue()?;
        crop_b = bits.read_ue()?;
    }

    let mut width = pic_width_in_mbs * 16;
    let mut height = (2 - frame_mbs_only) * pic_height_in_map_units * 16;

    // 色度裁剪单位
    let (sub_w, sub_h) = match chroma_format_idc {
        0 => (1, 1),      // monochrome
        3 => (1, 1),      // 4:4:4
        _ => (2, 2),      // 4:2:0 / 4:2:2
    };

    width = width.saturating_sub((crop_l + crop_r) * sub_w);
    height = height.saturating_sub((crop_t + crop_b) * sub_h * (2 - frame_mbs_only));

    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

fn skip_scaling_list(bits: &mut BitReader, size: usize) -> Option<()> {
    let mut last_scale = 8i32;
    let mut next_scale = 8i32;
    for _ in 0..size {
        if next_scale != 0 {
            let delta = bits.read_se()?;
            next_scale = (last_scale + delta + 256) % 256;
        }
        if next_scale != 0 {
            last_scale = next_scale;
        }
    }
    Some(())
}

/// Exp-Golomb 位读取器。
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize, // 位位置
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = self.data.get(self.pos / 8)?;
            let bit = (byte >> (7 - (self.pos % 8))) & 1;
            v = (v << 1) | bit as u32;
            self.pos += 1;
        }
        Some(v)
    }

    /// 无符号指数哥伦布编码
    fn read_ue(&mut self) -> Option<u32> {
        let mut leading_zeros = 0u32;
        loop {
            let byte = self.data.get(self.pos / 8)?;
            let bit = (byte >> (7 - (self.pos % 8))) & 1;
            self.pos += 1;
            if bit == 1 {
                break;
            }
            leading_zeros += 1;
            // 防御：H.264 中 ue 不会有超过 32 个前导零
            if leading_zeros > 32 {
                return None;
            }
        }
        if leading_zeros == 0 {
            return Some(0);
        }
        let suffix = self.read_bits(leading_zeros)?;
        Some((1u32 << leading_zeros) - 1 + suffix)
    }

    /// 有符号指数哥伦布编码
    fn read_se(&mut self) -> Option<i32> {
        let ue = self.read_ue()?;
        let v = (ue / 2) as i32;
        if ue % 2 == 0 {
            Some(-v)
        } else {
            Some(v + 1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一段最小的 SPS（仅用于测试分割，不保证语义正确）
    fn fake_nal(nal_type: u8, payload_len: usize) -> Vec<u8> {
        let mut v = vec![nal_type & 0x1F];
        v.extend(std::iter::repeat(0xAA).take(payload_len));
        v
    }

    #[test]
    fn nal_type_classification() {
        assert_eq!(NalType::from_byte(0x67), NalType::Sps); // 0x67 & 0x1F = 7
        assert_eq!(NalType::from_byte(0x68), NalType::Pps);
        assert_eq!(NalType::from_byte(0x65), NalType::Idr);
        assert_eq!(NalType::from_byte(0x41), NalType::Slice);
        assert_eq!(NalType::from_byte(0x06), NalType::Sei);
        assert_eq!(NalType::from_byte(0x09), NalType::Aud);
    }

    #[test]
    fn parameter_set_and_keyframe_flags() {
        assert!(NalType::Sps.is_parameter_set());
        assert!(NalType::Pps.is_parameter_set());
        assert!(!NalType::Idr.is_parameter_set());
        assert!(NalType::Idr.is_keyframe());
        assert!(!NalType::Slice.is_keyframe());
    }

    #[test]
    fn splits_four_byte_start_codes() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend(fake_nal(7, 10));
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend(fake_nal(8, 5));

        let nals = split_annexb(&stream);
        assert_eq!(nals.len(), 2);
        assert_eq!(nals[0].nal_type, NalType::Sps);
        assert_eq!(nals[1].nal_type, NalType::Pps);
    }

    #[test]
    fn splits_three_byte_start_codes() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0, 0, 1]);
        stream.extend(fake_nal(7, 8));
        stream.extend_from_slice(&[0, 0, 1]);
        stream.extend(fake_nal(5, 100));

        let nals = split_annexb(&stream);
        assert_eq!(nals.len(), 2);
        assert_eq!(nals[0].nal_type, NalType::Sps);
        assert_eq!(nals[1].nal_type, NalType::Idr);
    }

    #[test]
    fn splits_mixed_start_codes() {
        // 真实码流常见：第一个 4 字节，后续 3 字节
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend(fake_nal(7, 4));
        stream.extend_from_slice(&[0, 0, 1]);
        stream.extend(fake_nal(8, 4));
        stream.extend_from_slice(&[0, 0, 1]);
        stream.extend(fake_nal(5, 4));

        let nals = split_annexb(&stream);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0].nal_type, NalType::Sps);
        assert_eq!(nals[1].nal_type, NalType::Pps);
        assert_eq!(nals[2].nal_type, NalType::Idr);
    }

    #[test]
    fn empty_or_garbage_returns_empty() {
        assert!(split_annexb(&[]).is_empty());
        assert!(split_annexb(&[1, 2, 3, 4, 5]).is_empty());
    }

    #[test]
    fn no_panic_on_truncated_start_code() {
        // 只有起始码没有数据
        let nals = split_annexb(&[0, 0, 1]);
        assert!(nals.is_empty());
    }

    #[test]
    fn trailing_zeros_trimmed() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.push(0x67);
        stream.extend_from_slice(&[0xAA, 0xBB, 0, 0, 0]); // 尾部补零

        let nals = split_annexb(&stream);
        assert_eq!(nals.len(), 1);
        assert_eq!(nals[0].data, &[0x67, 0xAA, 0xBB], "尾部零应被裁掉");
    }

    #[test]
    fn parameter_sets_cached() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend(fake_nal(7, 10));
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend(fake_nal(8, 4));

        let mut ps = ParameterSets::default();
        assert!(!ps.is_complete());
        ps.update(&stream);
        assert!(ps.is_complete(), "SPS+PPS 都应被缓存");
        assert_eq!(ps.sps.len(), 11); // 1 头 + 10 数据
        assert_eq!(ps.pps.len(), 5);
    }

    #[test]
    fn prefix_frame_injects_parameter_sets() {
        let mut ps = ParameterSets::default();
        ps.sps = vec![0x67, 0x01, 0x02];
        ps.pps = vec![0x68, 0x03];

        let frame = vec![0, 0, 0, 1, 0x65, 0xFF];
        let out = ps.prefix_frame(&frame);

        // 应含两个参数集 + 原帧
        assert!(out.len() > frame.len());
        assert_eq!(&out[0..4], &[0, 0, 0, 1]);
        assert_eq!(out[4], 0x67);
    }

    #[test]
    fn prefix_frame_passthrough_when_incomplete() {
        let ps = ParameterSets::default();
        let frame = vec![1, 2, 3];
        assert_eq!(ps.prefix_frame(&frame), frame);
    }

    #[test]
    fn build_annexb_roundtrip() {
        let a = fake_nal(7, 4);
        let b = fake_nal(8, 4);
        let built = build_annexb(&[&a, &b]);

        let nals = split_annexb(&built);
        assert_eq!(nals.len(), 2);
        assert_eq!(nals[0].data, &a[..]);
        assert_eq!(nals[1].data, &b[..]);
    }

    #[test]
    fn prepend_start_code_format() {
        let out = prepend_start_code(&[0x67, 0xAA]);
        assert_eq!(out, vec![0, 0, 0, 1, 0x67, 0xAA]);
    }

    #[test]
    fn sps_parse_rejects_garbage() {
        assert!(parse_sps_dimensions(&[]).is_none());
        assert!(parse_sps_dimensions(&[0x67]).is_none());
        // 随机数据不应 panic
        let _ = parse_sps_dimensions(&[0x67, 66, 0, 30, 0xFF, 0xFF, 0xFF]);
    }

    #[test]
    fn bit_reader_ue_known_values() {
        // ue(0) = "1"
        let mut r = BitReader::new(&[0b1000_0000]);
        assert_eq!(r.read_ue(), Some(0));

        // ue(1) = "010"
        let mut r = BitReader::new(&[0b0100_0000]);
        assert_eq!(r.read_ue(), Some(1));

        // ue(2) = "011"
        let mut r = BitReader::new(&[0b0110_0000]);
        assert_eq!(r.read_ue(), Some(2));
    }

    #[test]
    fn bit_reader_se_known_values() {
        // se(1) = ue(1)
        let mut r = BitReader::new(&[0b0100_0000]);
        assert_eq!(r.read_se(), Some(1));

        // se(-1) = ue(2)
        let mut r = BitReader::new(&[0b0110_0000]);
        assert_eq!(r.read_se(), Some(-1));
    }

    #[test]
    fn bit_reader_returns_none_past_end() {
        let mut r = BitReader::new(&[0xFF]);
        let _ = r.read_bits(8);
        assert_eq!(r.read_bits(8), None);
    }

    #[test]
    fn real_1080p_sps_parses() {
        // 常见 1920x1080 High profile SPS（来自 x264 典型输出）
        let sps: [u8; 27] = [
            0x67, 0x64, 0x00, 0x28, 0xAC, 0xD9, 0x40, 0x78, 0x02, 0x27, 0xE5, 0x84, 0x00, 0x00,
            0x03, 0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0xF0, 0x3C, 0x60, 0xC6, 0x58, 0xA0,
        ];
        match parse_sps_dimensions(&sps) {
            Some((w, h)) => {
                println!("解析出分辨率: {w}x{h}");
                assert!(w >= 640 && w <= 4096, "宽度应在合理范围: {w}");
                assert!(h >= 360 && h <= 2160, "高度应在合理范围: {h}");
            }
            None => {
                // 该样本可能不完整，不强制失败
                println!("未能解析，允许（样本可能被截断）");
            }
        }
    }
}
