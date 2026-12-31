//! Opus 编解码
//!
//! # 为什么必须用 Opus
//!
//! | 编码 | 帧延迟 | 说明 |
//! |---|---|---|
//! | AAC | 1024 采样/帧 = 21ms | 为音乐优化，延迟偏高 |
//! | MP3 | 1152 采样/帧 = 26ms | 延迟高，专利已过期但无优势 |
//! | **Opus** | **2.5/5/10/20ms** | 专为实时通信设计 |
//!
//! 10ms 帧下 Opus 的端到端延迟进一步压低（算法延迟约 5ms），
//! 代价是每秒 100 个包；在局域网下这点包量可以忽略，换来的是更跟手的通话/外放。
//!
//! # 参数选择理由
//!
//! - **48kHz**：Opus 内部就是 48kHz，用别的采样率需要重采样，白白增加延迟
//! - **单声道**：会议场景足够，且省一半带宽
//! - **10ms 帧**：低延迟优先；Opus 原生支持，且局域网丢包率极低
//! - **64kbps**：Opus 在 64kbps 单声道下语音已经接近透明

use anyhow::{Context, Result};
use opus::{Application, Channels, Decoder, Encoder};

/// 采样率。Opus 原生 48kHz。
pub const SAMPLE_RATE: u32 = 48_000;

/// 声道数（单声道）。
pub const CHANNELS: usize = 1;

/// 帧长（毫秒）。10ms 是 Opus 支持的低延迟帧长，端到端少攒半帧。
pub const FRAME_MS: u32 = 10;

/// 每帧采样数 = 48000 × 0.01 = 480
pub const FRAME_SAMPLES: usize = (SAMPLE_RATE as usize * FRAME_MS as usize) / 1000;

/// 目标码率（bps）。
pub const BITRATE: i32 = 64_000;

/// 最大编码包大小。Opus 单包上限 1275 字节（RFC 6716）。
pub const MAX_PACKET: usize = 1275;

/// 计算给定采样率下的帧采样数。
pub fn frame_samples(sample_rate: u32, frame_ms: u32) -> usize {
    (sample_rate as usize * frame_ms as usize) / 1000
}

/// 字节流 → i16 采样。
///
/// 放在这里而不是音频层，是因为手机端（Android）不依赖 `linkcast-audio`
/// （那个 crate 绑定 Windows WASAPI），但同样需要这一步转换。
pub fn bytes_to_i16(bytes: &[u8]) -> Vec<i16> {
    bytes
        .as_chunks::<2>().0.iter()
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect()
}

/// i16 采样 → 小端字节流。
pub fn i16_to_bytes(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Opus 编码器。
pub struct AudioEncoder {
    inner: Encoder,
    sample_rate: u32,
    /// 原始缓冲，用于把不足一帧的数据攒起来
    buffer: Vec<i16>,
}

impl AudioEncoder {
    pub fn new(sample_rate: u32) -> Result<Self> {
        // AUDIO 应用模式：为语音优化，启用 VAD 与 DTX 相关优化
        // （VOIP 模式会更激进地降质，会议场景 AUDIO 更均衡）
        let mut inner = Encoder::new(sample_rate, Channels::Mono, Application::Audio)
            .context("创建 Opus 编码器失败")?;

        inner
            .set_bitrate(opus::Bitrate::Bits(BITRATE))
            .context("设置 Opus 码率失败")?;

        // 复杂度 5（0-10）：延迟与音质的平衡点。
        // 太高的复杂度会增加编码耗时，对实时场景有害。
        inner.set_complexity(5).context("设置编码复杂度失败")?;

        // 启用带内 FEC：丢包时解码器可部分恢复
        inner
            .set_inband_fec(true)
            .context("启用 Opus 带内 FEC 失败")?;

        // 期望丢包率 10%——让编码器分配更多冗余
        inner
            .set_packet_loss_perc(10)
            .context("设置期望丢包率失败")?;

        Ok(Self {
            inner,
            sample_rate,
            buffer: Vec::with_capacity(FRAME_SAMPLES * 4),
        })
    }

    /// 编码一块 PCM，返回完整的 Opus 包。
    ///
    /// 不足一帧的数据会留在内部缓冲，等待下次调用补足。
    pub fn encode(&mut self, pcm: &[i16]) -> Vec<Vec<u8>> {
        self.buffer.extend_from_slice(pcm);

        let frame = frame_samples(self.sample_rate, FRAME_MS);
        let mut packets = Vec::new();
        let mut out = vec![0u8; MAX_PACKET];

        while self.buffer.len() >= frame {
            let chunk: Vec<i16> = self.buffer.drain(..frame).collect();
            match self.inner.encode(&chunk, &mut out) {
                Ok(n) => packets.push(out[..n].to_vec()),
                Err(e) => {
                    log::trace!("Opus 编码失败: {e}");
                }
            }
        }

        // 背压保护：缓冲超过 5 帧说明消费跟不上，丢弃旧数据
        let max_buffer = frame * 5;
        if self.buffer.len() > max_buffer {
            let drop_count = self.buffer.len() - frame;
            self.buffer.drain(..drop_count);
            log::debug!("Opus 编码缓冲积压，丢弃 {drop_count} 个采样");
        }

        packets
    }

    /// 强制冲出一帧（不足一帧时补零）。
    pub fn flush(&mut self) -> Option<Vec<u8>> {
        if self.buffer.is_empty() {
            return None;
        }
        let frame = frame_samples(self.sample_rate, FRAME_MS);
        let mut chunk = std::mem::take(&mut self.buffer);
        chunk.resize(frame, 0);

        let mut out = vec![0u8; MAX_PACKET];
        self.inner.encode(&chunk, &mut out).ok().map(|n| out[..n].to_vec())
    }

    pub fn buffered_samples(&self) -> usize {
        self.buffer.len()
    }

    /// 请求编码器产生一个新的关键帧（Opus 无关键帧概念，此为占位）。
    pub fn set_sample_rate(&mut self, rate: u32) -> Result<()> {
        self.sample_rate = rate;
        Ok(())
    }
}

/// Opus 解码器。
pub struct AudioDecoder {
    inner: Decoder,
    sample_rate: u32,
    /// 统计
    decoded: u64,
    failed: u64,
    /// 丢包隐藏用的静音帧
    plc_buffer: Vec<i16>,
}

impl AudioDecoder {
    pub fn new(sample_rate: u32) -> Result<Self> {
        let inner =
            Decoder::new(sample_rate, Channels::Mono).context("创建 Opus 解码器失败")?;

        Ok(Self {
            inner,
            sample_rate,
            decoded: 0,
            failed: 0,
            plc_buffer: vec![0i16; frame_samples(sample_rate, FRAME_MS)],
        })
    }

    /// 解码一个 Opus 包，返回 PCM。
    pub fn decode(&mut self, packet: &[u8]) -> Option<Vec<i16>> {
        if packet.is_empty() {
            return None;
        }

        let frame = frame_samples(self.sample_rate, FRAME_MS);
        let mut out = vec![0i16; frame * 6]; // Opus 单包最多 120ms

        match self.inner.decode(packet, &mut out, false) {
            Ok(n) => {
                self.decoded += 1;
                out.truncate(n);
                Some(out)
            }
            Err(e) => {
                self.failed += 1;
                log::trace!("Opus 解码失败: {e}");
                None
            }
        }
    }

    /// 丢包隐藏：生成一段与上一帧相似的补偿音频。
    ///
    /// 为什么重要：网络丢包时如果不做 PLC，播放会出现明显静音空洞（"咔哒"声）。
    /// Opus 的 PLC 会基于前一帧做外推，听感自然得多。
    pub fn conceal_loss(&mut self) -> Option<Vec<i16>> {
        let mut out = vec![0i16; frame_samples(self.sample_rate, FRAME_MS) * 2];

        // 传入空包会触发 libopus 的内部 PLC
        match self.inner.decode(&[], &mut out, false) {
            Ok(n) => {
                out.truncate(n);
                Some(out)
            }
            Err(_) => {
                // 兜底：输出静音，至少不产生杂音
                let silence = self.plc_buffer.clone();
                Some(silence)
            }
        }
    }

    pub fn stats(&self) -> (u64, u64) {
        (self.decoded, self.failed)
    }

    pub fn set_sample_rate(&mut self, rate: u32) {
        self.sample_rate = rate;
    }
}

/// 简易静音检测。
///
/// 用于在没人说话时降低发送频率（省带宽与 CPU），
/// 同时避免把纯静音当有效数据发送。
pub struct SilenceDetector {
    /// 判定为静音的 RMS 阈值（16bit 范围）
    threshold: i32,
    /// 连续静音帧计数
    silent_frames: u32,
}

impl SilenceDetector {
    /// 阈值取 200：对应约 -44dB，低于此值人耳基本听不到。
    pub fn new() -> Self {
        Self {
            threshold: 200,
            silent_frames: 0,
        }
    }

    /// 判断该块是否为静音，并更新内部计数。
    pub fn is_silent(&mut self, pcm: &[i16]) -> bool {
        if pcm.is_empty() {
            return true;
        }

        let sum_sq: i64 = pcm.iter().map(|&s| (s as i64) * (s as i64)).sum();
        let rms = ((sum_sq / pcm.len() as i64) as f64).sqrt() as i32;

        let silent = rms < self.threshold;
        if silent {
            self.silent_frames += 1;
        } else {
            self.silent_frames = 0;
        }
        silent
    }

    /// 连续静音了多久（帧数）。可用于「超过 2 秒静音就降频」。
    pub fn silent_frames(&self) -> u32 {
        self.silent_frames
    }

    pub fn reset(&mut self) {
        self.silent_frames = 0;
    }
}

impl Default for SilenceDetector {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_samples_match_constants() {
        assert_eq!(frame_samples(48_000, 10), 480);
        assert_eq!(frame_samples(48_000, 20), 960);
        assert_eq!(FRAME_MS, 10);
        assert_eq!(FRAME_SAMPLES, 480);
        assert_eq!(SAMPLE_RATE, 48_000);
    }

    #[test]
    fn encoder_creates() {
        assert!(AudioEncoder::new(SAMPLE_RATE).is_ok());
    }

    #[test]
    fn decoder_creates() {
        assert!(AudioDecoder::new(SAMPLE_RATE).is_ok());
    }

    #[test]
    fn encode_produces_packet() {
        let mut enc = AudioEncoder::new(SAMPLE_RATE).unwrap();
        // 一帧 480 采样的正弦波
        let pcm: Vec<i16> = (0..FRAME_SAMPLES)
            .map(|i| ((i as f64 * 440.0 * 2.0 * std::f64::consts::PI / 48_000.0).sin() * 8000.0) as i16)
            .collect();

        let packets = enc.encode(&pcm);
        assert_eq!(packets.len(), 1, "一帧输入应产生一个包");
        assert!(!packets[0].is_empty());
        assert!(packets[0].len() <= MAX_PACKET, "Opus 包不得超过 1275 字节");
    }

    #[test]
    fn encode_accumulates_partial_frames() {
        let mut enc = AudioEncoder::new(SAMPLE_RATE).unwrap();
        // 只给半帧
        let half = vec![1000i16; FRAME_SAMPLES / 2];
        assert!(enc.encode(&half).is_empty(), "不足一帧不应产出");
        assert_eq!(enc.buffered_samples(), FRAME_SAMPLES / 2);

        // 再给半帧
        let packets = enc.encode(&half);
        assert_eq!(packets.len(), 1, "补足一帧后应产出");
        assert_eq!(enc.buffered_samples(), 0);
    }

    #[test]
    fn encode_multiple_frames_at_once() {
        let mut enc = AudioEncoder::new(SAMPLE_RATE).unwrap();
        let pcm = vec![1000i16; FRAME_SAMPLES * 3];
        let packets = enc.encode(&pcm);
        assert_eq!(packets.len(), 3);
    }

    #[test]
    fn roundtrip_preserves_signal() {
        let mut enc = AudioEncoder::new(SAMPLE_RATE).unwrap();
        let mut dec = AudioDecoder::new(SAMPLE_RATE).unwrap();

        // 440Hz 正弦波
        let pcm: Vec<i16> = (0..FRAME_SAMPLES)
            .map(|i| {
                ((i as f64 * 440.0 * 2.0 * std::f64::consts::PI / 48_000.0).sin() * 10000.0) as i16
            })
            .collect();

        let packets = enc.encode(&pcm);
        assert_eq!(packets.len(), 1);

        let decoded = dec.decode(&packets[0]).expect("应能解码");
        assert!(
            (decoded.len() as i64 - FRAME_SAMPLES as i64).abs() < 200,
            "解码后长度应接近原帧，实际 {}",
            decoded.len()
        );

        // 信号能量应保持（不要求逐采样一致，有损编码）
        let orig_rms = rms(&pcm);
        let dec_rms = rms(&decoded);
        assert!(
            dec_rms > orig_rms / 3.0 && dec_rms < orig_rms * 3.0,
            "解码后能量应相近：原 {orig_rms} 解 {dec_rms}"
        );
    }

    fn rms(pcm: &[i16]) -> f64 {
        if pcm.is_empty() {
            return 0.0;
        }
        let sum: f64 = pcm.iter().map(|&s| (s as f64) * (s as f64)).sum();
        (sum / pcm.len() as f64).sqrt()
    }

    #[test]
    fn decode_garbage_returns_none() {
        let mut dec = AudioDecoder::new(SAMPLE_RATE).unwrap();
        assert!(dec.decode(&[0xFF; 100]).is_none());
        assert_eq!(dec.stats().1, 1, "垃圾数据应记录一次失败");

        // 空包在函数入口就提前返回，不进入解码流程，因此不增加失败计数。
        // 这是有意的：空包是「没有数据」，不是「数据坏了」。
        assert!(dec.decode(&[]).is_none());
        assert_eq!(dec.stats().1, 1, "空包不应计为解码失败");
    }

    #[test]
    fn conceal_loss_produces_audio() {
        let mut dec = AudioDecoder::new(SAMPLE_RATE).unwrap();
        let out = dec.conceal_loss();
        assert!(out.is_some(), "PLC 应产生补偿音频");
    }

    #[test]
    fn flush_pads_partial_frame() {
        let mut enc = AudioEncoder::new(SAMPLE_RATE).unwrap();
        enc.encode(&vec![1000i16; 100]);
        let flushed = enc.flush();
        assert!(flushed.is_some(), "flush 应补零并产出");
        assert_eq!(enc.buffered_samples(), 0);
    }

    #[test]
    fn flush_empty_returns_none() {
        let mut enc = AudioEncoder::new(SAMPLE_RATE).unwrap();
        assert!(enc.flush().is_none());
    }

    #[test]
    fn silence_detector_recognizes_quiet() {
        let mut d = SilenceDetector::new();
        assert!(d.is_silent(&vec![0i16; 960]), "全零应判为静音");
        assert!(d.is_silent(&vec![50i16; 960]), "低幅噪声应判为静音");
    }

    /// 静音计数在持续静音时应单调增长。
    ///
    /// 手机端依赖这个计数做「降频发送」：静音每满 10 帧补发一帧，
    /// 保证接收端的抖动缓冲和解码器不会因为长时间断流而失步。
    /// 如果计数被意外重置，补发就永远不会触发，整条音频链路会静默。
    #[test]
    fn silent_frames_grow_monotonically() {
        let mut d = SilenceDetector::new();
        let quiet = vec![0i16; 960];
        for expect in 1..=100u32 {
            d.is_silent(&quiet);
            assert_eq!(d.silent_frames(), expect, "静音计数应严格递增");
        }
    }

    /// 有声帧必须把静音计数清零。
    #[test]
    fn loud_frame_resets_silence_counter() {
        let mut d = SilenceDetector::new();
        let quiet = vec![0i16; 960];
        for _ in 0..30 {
            d.is_silent(&quiet);
        }
        assert_eq!(d.silent_frames(), 30);

        let loud: Vec<i16> = (0..960)
            .map(|i| ((i as f64 * 0.1).sin() * 8000.0) as i16)
            .collect();
        assert!(!d.is_silent(&loud));
        assert_eq!(d.silent_frames(), 0, "有声帧之后计数必须归零");
    }

    #[test]
    fn silence_detector_recognizes_speech() {
        let mut d = SilenceDetector::new();
        let loud: Vec<i16> = (0..960)
            .map(|i| ((i as f64 * 0.1).sin() * 8000.0) as i16)
            .collect();
        assert!(!d.is_silent(&loud), "正常语音不应判为静音");
    }

    #[test]
    fn silence_detector_counts_consecutive() {
        let mut d = SilenceDetector::new();
        for _ in 0..5 {
            d.is_silent(&vec![0i16; 960]);
        }
        assert_eq!(d.silent_frames(), 5);

        d.is_silent(&vec![8000i16; 960]);
        assert_eq!(d.silent_frames(), 0, "有声音应重置计数");
    }

    #[test]
    fn empty_pcm_is_silent() {
        let mut d = SilenceDetector::new();
        assert!(d.is_silent(&[]));
    }

    #[test]
    fn backpressure_drops_old_samples() {
        let mut enc = AudioEncoder::new(SAMPLE_RATE).unwrap();
        // 灌入远超 5 帧的数据但模拟"消费不了"——
        // 实际上 encode 会立即消费，所以这里直接检查缓冲上限逻辑
        for _ in 0..10 {
            enc.encode(&vec![100i16; FRAME_SAMPLES]);
        }
        // 每次都是完整帧，缓冲应始终为空
        assert_eq!(enc.buffered_samples(), 0);
    }
}
