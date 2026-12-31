//! 音频格式转换
//!
//! WASAPI 混音格式几乎总是 **32bit float、立体声、48kHz**，
//! 而 Opus 编码需要 **16bit 整数、单声道或立体声**。
//!
//! 这里负责这一步转换。看似简单，但有两个坑：
//!
//! 1. **浮点范围**：WASAPI 的 float 可能超出 [-1, 1]（削波），
//!    直接乘会溢出。必须 clamp。
//! 2. **下混会削波**：立体声相加再除以 2 是安全的；
//!    但若用「相加不除」，左右都满幅时会溢出。

use crate::AudioFormat;

/// PCM 采样格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    /// 16 位有符号整数（最常用）
    I16,
    /// 32 位浮点（WASAPI 混音格式）
    F32,
    /// 32 位有符号整数
    I32,
}

impl SampleFormat {
    pub fn from_bits(bits: u16) -> Self {
        match bits {
            32 => Self::F32,
            _ => Self::I16,
        }
    }

    pub fn bytes(self) -> usize {
        match self {
            Self::I16 => 2,
            Self::F32 | Self::I32 => 4,
        }
    }
}

/// 把任意格式的 PCM 转成 16bit 单声道（Opus 输入格式）。
pub fn to_mono_i16(input: &[u8], src: AudioFormat, src_fmt: SampleFormat) -> Vec<i16> {
    let sample_bytes = src_fmt.bytes();
    let ch = src.channels.max(1) as usize;
    let frame_bytes = sample_bytes * ch;
    if frame_bytes == 0 || input.is_empty() {
        return Vec::new();
    }

    let frames = input.len() / frame_bytes;
    let mut out = Vec::with_capacity(frames);

    // 优化路径：源就是 16bit 整数时走纯整数运算。
    // 走 float 往返会损失精度（1000 → 999），累积后是可闻的音量衰减与量化噪声。
    if src_fmt == SampleFormat::I16 {
        for f in 0..frames {
            let base = f * frame_bytes;
            let mut acc = 0i32;
            for c in 0..ch {
                let off = base + c * 2;
                if off + 2 > input.len() {
                    break;
                }
                acc += i16::from_le_bytes([input[off], input[off + 1]]) as i32;
            }
            // 整数除法下混，四舍五入
            out.push(((acc + (ch as i32 / 2)) / ch as i32).clamp(-32768, 32767) as i16);
        }
        return out;
    }

    for f in 0..frames {
        let base = f * frame_bytes;
        let mut acc = 0f32;

        for c in 0..ch {
            let off = base + c * sample_bytes;
            if off + sample_bytes > input.len() {
                break;
            }
            let s = read_sample(&input[off..off + sample_bytes], src_fmt);
            acc += s;
        }

        // 下混：取平均而非求和，避免满幅时削波
        let mono = acc / ch as f32;
        out.push(float_to_i16(mono));
    }

    out
}

/// 读取单个采样为 f32（范围 -1.0 ~ 1.0）。
fn read_sample(bytes: &[u8], fmt: SampleFormat) -> f32 {
    match fmt {
        SampleFormat::I16 => {
            let v = i16::from_le_bytes([bytes[0], bytes[1]]);
            v as f32 / 32768.0
        }
        SampleFormat::I32 => {
            if bytes.len() < 4 {
                return 0.0;
            }
            let v = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            v as f32 / 2_147_483_648.0
        }
        SampleFormat::F32 => {
            if bytes.len() < 4 {
                return 0.0;
            }
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        }
    }
}

/// f32 → i16，带 clamp。
fn float_to_i16(v: f32) -> i16 {
    // NaN 视为静音；超范围削波
    if !v.is_finite() {
        return 0;
    }
    let clamped = v.clamp(-1.0, 1.0);
    (clamped * 32767.0) as i16
}

/// i16 → 小端字节（用于发给 Opus 编码器或写虚拟声卡）。
pub fn i16_to_bytes(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// 字节 → i16 采样。
pub fn bytes_to_i16(bytes: &[u8]) -> Vec<i16> {
    bytes
        .as_chunks::<2>().0.iter()
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect()
}

/// 重采样：48kHz → 其它采样率（线性插值）。
///
/// 仅在 Opus 输入必须为 48kHz 而设备输出别的采样率时使用。
/// 语音场景线性插值足够；音乐场景需要更高阶滤波，
/// 但本项目不处理音乐回传（需求 A 是会议/视频声音）。
pub fn resample_linear(input: &[i16], from_hz: u32, to_hz: u32) -> Vec<i16> {
    if from_hz == to_hz || input.is_empty() {
        return input.to_vec();
    }
    if from_hz == 0 || to_hz == 0 {
        return Vec::new();
    }

    let ratio = from_hz as f64 / to_hz as f64;
    let out_len = ((input.len() as f64) / ratio).floor() as usize;
    let mut out = Vec::with_capacity(out_len);

    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos.floor() as usize;
        let frac = pos - idx as f64;

        let a = input.get(idx).copied().unwrap_or(0) as f64;
        let b = input.get(idx + 1).copied().unwrap_or(a as i16) as f64;
        let v = a + (b - a) * frac;
        out.push(v.round().clamp(-32768.0, 32767.0) as i16);
    }

    out
}

/// 帧化：把连续采样切成 Opus 需要的定长帧。
///
/// 返回完整帧列表，剩余不足一帧的数据留在 `remainder`。
pub struct FrameConverter {
    frame_samples: usize,
    pending: Vec<i16>,
}

impl FrameConverter {
    /// `frame_ms` 是 Opus 帧长（10/20/60 毫秒）。
    pub fn new(sample_rate: u32, frame_ms: u32) -> Self {
        let frame_samples = (sample_rate as usize * frame_ms as usize) / 1000;
        Self {
            frame_samples: frame_samples.max(1),
            pending: Vec::with_capacity(frame_samples.max(1) * 2),
        }
    }

    pub fn push(&mut self, samples: &[i16]) -> Vec<Vec<i16>> {
        self.pending.extend_from_slice(samples);
        let mut frames = Vec::new();

        while self.pending.len() >= self.frame_samples {
            let frame: Vec<i16> = self.pending.drain(..self.frame_samples).collect();
            frames.push(frame);
        }

        frames
    }

    /// 把剩余数据补齐成最后一帧（补零）。
    pub fn flush(&mut self) -> Option<Vec<i16>> {
        if self.pending.is_empty() {
            return None;
        }
        let mut frame = std::mem::take(&mut self.pending);
        frame.resize(self.frame_samples, 0);
        Some(frame)
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AudioFormat;

    fn fmt(channels: u16, bits: u16) -> AudioFormat {
        AudioFormat {
            sample_rate: 48_000,
            channels,
            bits_per_sample: bits,
        }
    }

    #[test]
    fn i16_stereo_to_mono_averages() {
        // 左 +0.5, 右 +0.25 → 均值 +0.375
        let left = (0.5f32 * 32767.0) as i16;
        let right = (0.25f32 * 32767.0) as i16;
        let mut input = Vec::new();
        input.extend_from_slice(&left.to_le_bytes());
        input.extend_from_slice(&right.to_le_bytes());

        let out = to_mono_i16(&input, fmt(2, 16), SampleFormat::I16);
        assert_eq!(out.len(), 1);
        let expected = ((0.375f32) * 32767.0) as i16;
        assert!(
            (out[0] as i32 - expected as i32).abs() <= 2,
            "下混应取平均，实际 {} 期望 {}",
            out[0],
            expected
        );
    }

    #[test]
    fn full_scale_stereo_does_not_clip() {
        // 左右都满幅，取平均后仍是满幅，不应溢出
        let max = i16::MAX;
        let mut input = Vec::new();
        input.extend_from_slice(&max.to_le_bytes());
        input.extend_from_slice(&max.to_le_bytes());

        let out = to_mono_i16(&input, fmt(2, 16), SampleFormat::I16);
        assert!(out[0] > 32000, "满幅输入应得到接近满幅的输出");
    }

    #[test]
    fn f32_input_converted() {
        let mut input = Vec::new();
        input.extend_from_slice(&0.5f32.to_le_bytes());
        input.extend_from_slice(&0.5f32.to_le_bytes());

        let out = to_mono_i16(&input, fmt(2, 32), SampleFormat::F32);
        assert_eq!(out.len(), 1);
        assert!((out[0] as i32 - 16383).abs() < 100);
    }

    #[test]
    fn f32_out_of_range_clamped() {
        let mut input = Vec::new();
        input.extend_from_slice(&2.5f32.to_le_bytes()); // 超范围
        input.extend_from_slice(&2.5f32.to_le_bytes());

        let out = to_mono_i16(&input, fmt(2, 32), SampleFormat::F32);
        assert_eq!(out[0], 32767, "超范围应削波到最大值而非溢出");
    }

    #[test]
    fn f32_nan_treated_as_silence() {
        let mut input = Vec::new();
        input.extend_from_slice(&f32::NAN.to_le_bytes());
        input.extend_from_slice(&f32::NAN.to_le_bytes());
        let out = to_mono_i16(&input, fmt(2, 32), SampleFormat::F32);
        assert_eq!(out[0], 0, "NaN 应视为静音");
    }

    #[test]
    fn mono_passthrough() {
        let input = i16_to_bytes(&[1000, -1000, 2000]);
        let out = to_mono_i16(&input, fmt(1, 16), SampleFormat::I16);
        assert_eq!(out, vec![1000, -1000, 2000]);
    }

    #[test]
    fn empty_input() {
        assert!(to_mono_i16(&[], fmt(2, 16), SampleFormat::I16).is_empty());
    }

    #[test]
    fn partial_frame_ignored() {
        // 立体声 16bit，但只有 3 字节（不完整帧）
        let input = vec![1u8, 2, 3];
        let out = to_mono_i16(&input, fmt(2, 16), SampleFormat::I16);
        assert!(out.is_empty(), "不完整的帧应被忽略");
    }

    #[test]
    fn i16_bytes_roundtrip() {
        let orig = vec![0i16, 1, -1, 32767, -32768];
        let bytes = i16_to_bytes(&orig);
        assert_eq!(bytes_to_i16(&bytes), orig);
    }

    #[test]
    fn resample_same_rate_is_identity() {
        let input = vec![1i16, 2, 3, 4];
        assert_eq!(resample_linear(&input, 48_000, 48_000), input);
    }

    #[test]
    fn resample_downsamples_length() {
        let input = vec![0i16; 4800]; // 48kHz 下 100ms
        let out = resample_linear(&input, 48_000, 16_000);
        assert!(
            (out.len() as i32 - 1600).abs() <= 2,
            "48k→16k 应得到 1/3 长度，实际 {}",
            out.len()
        );
    }

    #[test]
    fn resample_preserves_dc_level() {
        let input = vec![1000i16; 100];
        let out = resample_linear(&input, 48_000, 24_000);
        assert!(out.iter().all(|&v| (v - 1000).abs() <= 1), "直流分量应保持");
    }

    #[test]
    fn frame_converter_produces_fixed_frames() {
        // 48kHz，20ms = 960 采样
        let mut fc = FrameConverter::new(48_000, 20);
        let frames = fc.push(&vec![0i16; 2000]);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].len(), 960);
        assert_eq!(fc.pending_len(), 80);
    }

    #[test]
    fn frame_converter_flush_pads() {
        let mut fc = FrameConverter::new(48_000, 20);
        fc.push(&vec![0i16; 100]);
        let last = fc.flush().expect("应有一帧");
        assert_eq!(last.len(), 960, "最后一帧补零到完整长度");
        assert!(fc.flush().is_none());
    }

    #[test]
    fn ten_ms_frame_size() {
        let fc = FrameConverter::new(48_000, 10);
        assert_eq!(fc.frame_samples, 480);
    }
}
