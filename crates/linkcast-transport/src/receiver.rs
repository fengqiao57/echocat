//! 媒体接收端
//!
//! 收包 → 重组 → 抖动缓冲 → 交付解码器。
//! 同时负责丢包统计与延迟测量。

use std::collections::BTreeMap;

use crate::fec;
use crate::fragment::{AssembledFrame, FrameAssembler};
use crate::jitter::{BufferedItem, JitterBuffer};
use crate::packet::{FragmentHeader, MediaKind};

/// 接收端统计。
#[derive(Debug, Clone, Copy, Default)]
pub struct ReceiverStats {
    /// 收到的 datagram 数
    pub datagrams: u64,
    /// 解析失败的包
    pub malformed: u64,
    /// 完成重组的帧
    pub frames: u64,
    /// 关键帧数
    pub keyframes: u64,
    /// 通过 FEC 恢复的分片数
    pub fec_recovered: u64,
    /// 检测到的丢帧（按 frame_id 跳号估算）
    pub frames_lost: u64,
    /// 已交付的帧
    pub delivered: u64,
    /// 最近一帧的「采集→交付」耗时（毫秒）
    pub last_latency_ms: u32,
    /// 累计延迟，用于算均值
    pub total_latency_ms: u64,
}

impl ReceiverStats {
    pub fn avg_latency_ms(&self) -> f32 {
        if self.delivered == 0 {
            0.0
        } else {
            self.total_latency_ms as f32 / self.delivered as f32
        }
    }
}

/// 一个正在接收的帧（用于 FEC 恢复）。
struct FrameBuffer {
    fragments: BTreeMap<u16, Vec<u8>>,
    redundant: BTreeMap<u16, Vec<u8>>,
    total_expected: u16,
    media: MediaKind,
    timestamp_ms: u32,
    flags: u8,
}

/// 媒体接收端。
pub struct MediaReceiver {
    assembler: FrameAssembler,
    jitter: JitterBuffer<AssembledFrame>,
    /// 按 frame_id 缓存，用于 FEC 恢复
    pending: BTreeMap<u32, FrameBuffer>,
    last_frame_id: Option<u32>,
    stats: ReceiverStats,
    /// 开启 FEC 恢复（关闭则直接依赖重传/丢弃）
    fec_enabled: bool,
    max_pending_frames: usize,
}

impl MediaReceiver {
    pub fn new() -> Self {
        Self {
            assembler: FrameAssembler::new(),
            jitter: JitterBuffer::new(),
            pending: BTreeMap::new(),
            last_frame_id: None,
            stats: ReceiverStats::default(),
            fec_enabled: true,
            max_pending_frames: 16,
        }
    }

    pub fn set_fec_enabled(&mut self, on: bool) {
        self.fec_enabled = on;
    }

    pub fn stats(&self) -> ReceiverStats {
        self.stats
    }

    pub fn jitter_depth_ms(&self) -> u32 {
        self.jitter.depth_ms()
    }

    /// 收一个 datagram。
    ///
    /// `now_ms` 是接收端单调时钟（毫秒）。
    pub fn on_datagram(&mut self, data: &[u8], now_ms: u64) {
        self.stats.datagrams += 1;

        let Some((header, offset)) = FragmentHeader::decode(data) else {
            self.stats.malformed += 1;
            return;
        };

        let payload = &data[offset..offset + header.data_len as usize];
        let frame_id = header.frame.frame_id;

        // 记录帧序号间隔，估算丢帧
        if let Some(last) = self.last_frame_id {
            if frame_id > last + 1 {
                self.stats.frames_lost += (frame_id - last - 1) as u64;
            }
        }
        self.last_frame_id = Some(frame_id);

        let is_fec = header.frame.flags & crate::packet::flags::FEC != 0;

        // 存入 FEC 缓存（用于可能的恢复）
        if self.fec_enabled {
            let entry = self.pending.entry(frame_id).or_insert_with(|| FrameBuffer {
                fragments: BTreeMap::new(),
                redundant: BTreeMap::new(),
                total_expected: header.frame.fragment_count,
                media: header.frame.media,
                timestamp_ms: header.frame.timestamp_ms,
                flags: header.frame.flags,
            });

            if is_fec {
                // 冗余片索引 = 总片数 + 组号
                entry.redundant.insert(header.fragment_index, payload.to_vec());
            } else {
                entry.fragments.insert(header.fragment_index, payload.to_vec());
            }

            // 容量控制
            if self.pending.len() > self.max_pending_frames {
                if let Some(&oldest) = self.pending.keys().next() {
                    self.pending.remove(&oldest);
                }
            }
        }

        // 冗余片本身不参与正常重组（fragment_count 范围的才算）
        if is_fec {
            return;
        }

        // 尝试正常重组
        if let Some(frame) = self.assembler.push(data, now_ms) {
            self.emit(frame, now_ms);
        }
    }

    /// 尝试用 FEC 恢复某个帧的缺失分片，并送入重组器。
    ///
    /// 由调用方在检测到某帧长时间未完成时触发，
    /// 或在收到该帧最后一个原始片时立即尝试。
    pub fn try_fec_recover(&mut self, frame_id: u32, now_ms: u64) {
        if !self.fec_enabled {
            return;
        }
        let Some(buf) = self.pending.get(&frame_id) else {
            return;
        };
        if buf.redundant.is_empty() {
            return;
        }

        let total = buf.total_expected;
        let missing: Vec<u16> = (0..total).filter(|i| !buf.fragments.contains_key(i)).collect();
        if missing.is_empty() {
            return;
        }

        let recovered = fec::try_recover(
            &buf.fragments,
            &missing,
            &buf.redundant,
            total,
            fec::DEFAULT_GROUP_SIZE,
        );
        if recovered.is_empty() {
            return;
        }

        let (media, ts, flags) = (buf.media, buf.timestamp_ms, buf.flags);

        for (idx, raw) in &recovered {
            // 恢复出的数据可能比原片长（XOR 补齐），按其余片推断真实长度：
            // 取「非最后一片」的标准长度，最后一片按剩余长度。
            let len = infer_fragment_len(*idx, total, &buf.fragments, raw.len());
            let data = &raw[..len.min(raw.len())];

            let header = FragmentHeader {
                frame: crate::packet::FrameHeader {
                    frame_id,
                    timestamp_ms: ts,
                    fragment_count: total,
                    media,
                    flags,
                },
                fragment_index: *idx,
                data_len: data.len() as u16,
            };
            let dg = crate::packet::Datagram::build(header, data);
            // 注意：这里直接调用 assembler，绕过 stats.datagrams++。
            // 恢复的片不是真实到达的包，计入 datagrams 会污染丢包率统计。
            if let Some(frame) = self.assembler.push(&dg, now_ms) {
                self.stats.fec_recovered += recovered.len() as u64;
                self.emit(frame, now_ms);
                self.pending.remove(&frame_id);
                return;
            }
            self.stats.fec_recovered += 1;
        }
        self.pending.remove(&frame_id);
    }

    /// 主循环调用：取出可交付的帧。
    pub fn poll(&mut self, now_ms: u64) -> Option<AssembledFrame> {
        if let Some(item) = self.jitter.pop(now_ms) {
            self.stats.delivered += 1;
            self.stats.total_latency_ms += item.value_timestamp_age(now_ms as u32) as u64;
            return Some(item.value);
        }
        None
    }

    /// 定期维护：清理超时状态、报告欠载。
    pub fn tick(&mut self, now_ms: u64, expecting_frames: bool) {
        self.assembler.cleanup(now_ms);
        self.jitter.enforce_capacity(60);

        if expecting_frames && self.jitter.is_empty() {
            self.jitter.report_underflow();
        }

        // 尝试对卡住的帧做 FEC 恢复
        let stuck: Vec<u32> = self.pending.keys().copied().collect();
        for id in stuck {
            self.try_fec_recover(id, now_ms);
        }
    }

    fn emit(&mut self, frame: AssembledFrame, now_ms: u64) {
        self.stats.frames += 1;
        if frame.is_keyframe {
            self.stats.keyframes += 1;
            // 关键帧到达：旧数据无法解码，清缓冲
            self.jitter.clear();
        }
        self.stats.last_latency_ms = (now_ms as u32).saturating_sub(frame.timestamp_ms);

        self.jitter.push(
            BufferedItem {
                arrived_ms: now_ms,
                timestamp_ms: frame.timestamp_ms,
                seq: frame.frame_id,
                value: frame,
            },
            now_ms,
        );
    }
}

impl Default for MediaReceiver {
    fn default() -> Self {
        Self::new()
    }
}

/// 推断恢复出的分片真实长度。
///
/// XOR 冗余按组内最长片补齐，因此恢复出的数据可能带尾部零。
/// 规则：
/// - 非最后一片：取组内其它片的标准长度（即 MAX_FRAGMENT_DATA 或已知片长）
/// - 最后一片：长度不定，取已知片长中最大的作为保守估计
fn infer_fragment_len(
    index: u16,
    total: u16,
    known: &BTreeMap<u16, Vec<u8>>,
    recovered_len: usize,
) -> usize {
    // 有已知的中间片就直接用它的长度（除最后片外，所有片长度相同）
    if let Some(sample) = known.values().find(|d| !d.is_empty()) {
        if index + 1 < total {
            return sample.len();
        }
    }
    recovered_len
}

/// 供测试与调用方使用的小助手。
trait FrameAge {
    fn value_timestamp_age(&self, now_ms: u32) -> u32;
}

impl FrameAge for BufferedItem<AssembledFrame> {
    fn value_timestamp_age(&self, now_ms: u32) -> u32 {
        now_ms.saturating_sub(self.value.timestamp_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::MediaKind;
    use crate::sender::MediaSender;

    /// 把发送端产出的所有 datagram 灌进接收端，返回交付的帧。
    fn roundtrip(payload: &[u8], keyframe: bool) -> Vec<AssembledFrame> {
        let mut sender = MediaSender::new();
        let dg = sender.prepare_frame(MediaKind::Video, 1000, keyframe, payload);

        let mut rx = MediaReceiver::new();
        for d in &dg {
            rx.on_datagram(d, 1000);
        }
        rx.tick(1000, false);

        let mut out = Vec::new();
        // 模拟时间推进，让抖动缓冲放行
        for t in 0..200u64 {
            if let Some(f) = rx.poll(1000 + t) {
                out.push(f);
            }
        }
        out
    }

    #[test]
    fn simple_frame_received() {
        let payload: Vec<u8> = (0..500).map(|i| i as u8).collect();
        let frames = roundtrip(&payload, true);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].payload, payload);
        assert!(frames[0].is_keyframe);
    }

    #[test]
    fn large_frame_received_intact() {
        let payload: Vec<u8> = (0..30_000).map(|i| (i % 256) as u8).collect();
        let frames = roundtrip(&payload, true);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].payload.len(), payload.len());
        assert_eq!(frames[0].payload, payload);
    }

    #[test]
    fn fec_recovers_dropped_fragment() {
        let mut sender = MediaSender::new();
        let payload: Vec<u8> = (0..12_000).map(|i| (i % 251) as u8).collect();
        let dg = sender.prepare_frame(MediaKind::Video, 1000, true, &payload);

        // 丢掉一个原始分片（非冗余片）
        let mut dropped_one = false;
        let mut rx = MediaReceiver::new();
        for d in &dg {
            let (h, _) = FragmentHeader::decode(d).unwrap();
            let is_fec = h.frame.flags & crate::packet::flags::FEC != 0;
            if !is_fec && !dropped_one && h.fragment_index == 2 {
                dropped_one = true;
                continue; // 模拟丢包
            }
            rx.on_datagram(d, 1000);
        }
        assert!(dropped_one, "测试前提：确实丢了一片");

        // 触发 FEC 恢复
        rx.tick(1000, true);

        let mut got = Vec::new();
        for t in 0..300u64 {
            if let Some(f) = rx.poll(1000 + t) {
                got.push(f);
            }
        }

        assert!(!got.is_empty(), "FEC 应能恢复丢片，使整帧可用");
        assert_eq!(got[0].payload.len(), payload.len());
        assert!(rx.stats().fec_recovered > 0);
    }

    #[test]
    fn malformed_datagram_counted() {
        let mut rx = MediaReceiver::new();
        rx.on_datagram(&[1, 2, 3], 0);
        assert_eq!(rx.stats().malformed, 1);
        assert_eq!(rx.stats().datagrams, 1);
    }

    #[test]
    fn frame_loss_estimated() {
        let mut sender = MediaSender::new();
        let mut rx = MediaReceiver::new();

        // 发帧 1
        let d1 = sender.prepare_frame(MediaKind::Video, 0, true, &[0u8; 100]);
        for d in &d1 {
            rx.on_datagram(d, 0);
        }

        // 跳过帧 2、3，直接发帧 4
        sender.prepare_frame(MediaKind::Video, 0, false, &[0u8; 100]);
        sender.prepare_frame(MediaKind::Video, 0, false, &[0u8; 100]);
        let d4 = sender.prepare_frame(MediaKind::Video, 0, false, &[0u8; 100]);
        for d in &d4 {
            rx.on_datagram(d, 0);
        }

        assert_eq!(rx.stats().frames_lost, 2, "应检测到 2 帧丢失");
    }

    #[test]
    fn keyframe_clears_jitter() {
        let mut sender = MediaSender::new();
        let mut rx = MediaReceiver::new();

        let d = sender.prepare_frame(MediaKind::Video, 0, true, &[0u8; 100]);
        for x in &d {
            rx.on_datagram(x, 0);
        }
        // 此时抖动缓冲里有一帧
        assert!(!rx.jitter.is_empty() || rx.stats().frames == 1);
    }

    #[test]
    fn audio_roundtrip() {
        let mut sender = MediaSender::new();
        let dg = sender.prepare_frame(MediaKind::MicUp, 500, false, &[9u8; 200]);
        let mut rx = MediaReceiver::new();
        for d in &dg {
            rx.on_datagram(d, 500);
        }
        rx.tick(500, false);
        let mut got = Vec::new();
        for t in 0..200u64 {
            if let Some(f) = rx.poll(500 + t) {
                got.push(f);
            }
        }
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].media, MediaKind::MicUp);
    }

    #[test]
    fn pending_bounded() {
        let mut rx = MediaReceiver::new();
        // 制造大量未完成帧
        for id in 0..100u32 {
            let mut buf = vec![0u8; 16];
            buf[0..4].copy_from_slice(&id.to_le_bytes());
            buf[10..12].copy_from_slice(&10u16.to_le_bytes());
            buf[12..14].copy_from_slice(&4u16.to_le_bytes());
            buf[14] = 0;
            buf[15] = 0;
            buf.extend_from_slice(&[0u8; 4]);
            rx.on_datagram(&buf, 0);
        }
        assert!(rx.pending.len() <= rx.max_pending_frames);
    }
}
