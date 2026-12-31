//! 分片与重组
//!
//! 视频关键帧可达 400KB，必须切片传输。
//! 重组的关键难点：
//!
//! 1. **分片乱序**：UDP 不保证顺序，需按 index 归位
//! 2. **丢片处理**：缺一片就整帧无用（H.264 无法容忍帧内空洞），
//!    所以要么等功能齐全，要么丢弃
//! 3. **内存上限**：不能无限缓存，必须设上限并主动淘汰
//! 4. **关键帧优先**：收到关键帧时，旧的非关键帧可以直接丢弃——
//!    反正后面的帧本来就要依赖关键帧

use std::collections::BTreeMap;

use crate::packet::{flags, FragmentHeader, MediaKind};

/// 切分一帧为多个分片。
pub struct FrameFragmenter {
    /// 每片最大净数据量
    max_fragment: usize,
}

impl FrameFragmenter {
    pub fn new(max_fragment: usize) -> Self {
        Self {
            max_fragment: max_fragment.clamp(64, crate::MAX_FRAGMENT_DATA),
        }
    }

    pub fn default_sized() -> Self {
        Self::new(crate::MAX_FRAGMENT_DATA)
    }

    /// 拆成一帧的所有分片（返回线格式字节，可直接 sendto）。
    pub fn fragment(
        &self,
        frame_id: u32,
        timestamp_ms: u32,
        media: MediaKind,
        is_keyframe: bool,
        payload: &[u8],
    ) -> Vec<Vec<u8>> {
        if payload.is_empty() {
            return Vec::new();
        }

        let count = payload.len().div_ceil(self.max_fragment);
        if count > crate::MAX_FRAGMENTS_PER_FRAME {
            // 帧过大直接拒绝——发送端应降码率，而不是硬塞
            log::warn!(
                "帧过大（{} 字节，需 {} 分片，上限 {}），已丢弃",
                payload.len(),
                count,
                crate::MAX_FRAGMENTS_PER_FRAME
            );
            return Vec::new();
        }

        let mut base_flags = 0u8;
        if is_keyframe {
            base_flags |= flags::KEYFRAME;
        }
        if media != MediaKind::Video {
            base_flags |= flags::AUDIO;
        }

        let mut out = Vec::with_capacity(count);
        for (i, chunk) in payload.chunks(self.max_fragment).enumerate() {
            let mut f = base_flags;
            if i == 0 {
                f |= flags::FIRST;
            }
            if i == count - 1 {
                f |= flags::LAST;
            }

            let header = FragmentHeader {
                frame: crate::packet::FrameHeader {
                    frame_id,
                    timestamp_ms,
                    fragment_count: count as u16,
                    media,
                    flags: f,
                },
                fragment_index: i as u16,
                data_len: chunk.len() as u16,
            };
            out.push(crate::packet::Datagram::build(header, chunk));
        }
        out
    }
}

/// 一帧的组装状态。
struct PartialFrame {
    media: MediaKind,
    timestamp_ms: u32,
    flags: u8,
    expected: u16,
    received: u16,
    /// 按 index 存分片，保证输出顺序正确
    parts: BTreeMap<u16, Vec<u8>>,
    /// 首个分片到达的时间（用于超时淘汰）
    first_seen: u64,
}

/// 接收端的帧重组器。
///
/// 用法：
/// ```ignore
/// if let Some(frame) = assembler.push(&datagram, now_ms) {
///     // frame 是完整的一帧，可交给解码器
/// }
/// ```
pub struct FrameAssembler {
    /// 最大同时缓冲的帧数。超过则淘汰最旧的。
    max_frames: usize,
    /// 单帧超时（毫秒）。超过则丢弃，避免慢速泄漏。
    frame_timeout_ms: u64,
    frames: BTreeMap<u32, PartialFrame>,
    /// 统计
    completed: u64,
    dropped_incomplete: u64,
    dropped_overflow: u64,
    /// 已交付的最大帧序号。小于它的帧视为过期（乱序到达的旧帧）
    highest_delivered: u32,
}

impl FrameAssembler {
    pub fn new() -> Self {
        Self {
            max_frames: 32,
            frame_timeout_ms: 200,
            frames: BTreeMap::new(),
            completed: 0,
            dropped_incomplete: 0,
            dropped_overflow: 0,
            highest_delivered: 0,
        }
    }

    /// 推入一个分片。若该帧凑齐，返回完整数据。
    pub fn push(&mut self, datagram: &[u8], now_ms: u64) -> Option<AssembledFrame> {
        let (header, offset) = FragmentHeader::decode(datagram)?;
        let data = datagram.get(offset..offset + header.data_len as usize)?;

        let frame_id = header.frame.frame_id;

        // 比已交付更早的帧：迟到包，直接丢
        if self.highest_delivered > 0 && frame_id < self.highest_delivered {
            return None;
        }

        // 收到关键帧：丢弃所有更早的非关键帧（它们已无解码价值）
        if header.frame.is_keyframe() {
            self.frames.retain(|&id, f| id >= frame_id || f.flags & flags::KEYFRAME != 0);
        }

        // 容量控制
        if self.frames.len() >= self.max_frames && !self.frames.contains_key(&frame_id) {
            // 淘汰最小 frame_id（最旧）
            if let Some((&oldest, _)) = self.frames.iter().next() {
                self.frames.remove(&oldest);
                self.dropped_overflow += 1;
            }
        }

        let entry = self.frames.entry(frame_id).or_insert_with(|| PartialFrame {
            media: header.frame.media,
            timestamp_ms: header.frame.timestamp_ms,
            flags: header.frame.flags,
            expected: header.frame.fragment_count,
            received: 0,
            parts: BTreeMap::new(),
            first_seen: now_ms,
        });

        // 重复分片：忽略（不影响正确性，但防止重复计数）
        if entry.parts.contains_key(&header.fragment_index) {
            return None;
        }

        // 分片数不一致：说明发送端重新发了同一 frame_id 的不同版本，丢弃旧状态
        if entry.expected != header.frame.fragment_count {
            *entry = PartialFrame {
                media: header.frame.media,
                timestamp_ms: header.frame.timestamp_ms,
                flags: header.frame.flags,
                expected: header.frame.fragment_count,
                received: 0,
                parts: BTreeMap::new(),
                first_seen: now_ms,
            };
        }

        entry.parts.insert(header.fragment_index, data.to_vec());
        entry.received += 1;

        if entry.received < entry.expected {
            return None;
        }

        // 凑齐，拼装
        let frame = self.frames.remove(&frame_id)?;
        let total: usize = frame.parts.values().map(|p| p.len()).sum();
        let mut payload = Vec::with_capacity(total);
        for part in frame.parts.values() {
            payload.extend_from_slice(part);
        }

        self.completed += 1;
        self.highest_delivered = self.highest_delivered.max(frame_id);

        Some(AssembledFrame {
            frame_id,
            timestamp_ms: frame.timestamp_ms,
            media: frame.media,
            is_keyframe: frame.flags & flags::KEYFRAME != 0,
            payload,
        })
    }

    /// 定期调用，清理超时的半成品帧。
    pub fn cleanup(&mut self, now_ms: u64) {
        let timeout = self.frame_timeout_ms;
        let before = self.frames.len();
        self.frames
            .retain(|_, f| now_ms.saturating_sub(f.first_seen) < timeout);
        let dropped = before - self.frames.len();
        if dropped > 0 {
            self.dropped_incomplete += dropped as u64;
            log::trace!("清理 {dropped} 个超时半成品帧");
        }
    }

    /// 当前缓冲了多少半成品帧。
    pub fn pending(&self) -> usize {
        self.frames.len()
    }

    pub fn stats(&self) -> AssemblerStats {
        AssemblerStats {
            completed: self.completed,
            dropped_incomplete: self.dropped_incomplete,
            dropped_overflow: self.dropped_overflow,
            pending: self.frames.len() as u64,
        }
    }
}

impl Default for FrameAssembler {
    fn default() -> Self {
        Self::new()
    }
}

/// 重组完成的一帧。
#[derive(Debug, Clone)]
pub struct AssembledFrame {
    pub frame_id: u32,
    pub timestamp_ms: u32,
    pub media: MediaKind,
    pub is_keyframe: bool,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AssemblerStats {
    pub completed: u64,
    pub dropped_incomplete: u64,
    pub dropped_overflow: u64,
    pub pending: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::{flags, MediaKind};

    fn frag(payload: &[u8], id: u32, key: bool, max: usize) -> Vec<Vec<u8>> {
        FrameFragmenter::new(max).fragment(id, 1000, MediaKind::Video, key, payload)
    }

    #[test]
    fn single_fragment_roundtrip() {
        let mut asm = FrameAssembler::new();
        let data = vec![7u8; 100];
        let parts = frag(&data, 1, true, 1200);
        assert_eq!(parts.len(), 1);

        let frame = asm.push(&parts[0], 0).expect("should assemble");
        assert_eq!(frame.payload, data);
        assert_eq!(frame.frame_id, 1);
        assert!(frame.is_keyframe);
    }

    #[test]
    fn multi_fragment_in_order() {
        let mut asm = FrameAssembler::new();
        let data: Vec<u8> = (0..2500).map(|i| (i % 251) as u8).collect();
        let parts = frag(&data, 5, true, 1000);
        assert_eq!(parts.len(), 3);

        let mut result = None;
        for p in &parts {
            if let Some(f) = asm.push(p, 0) {
                result = Some(f);
            }
        }
        let f = result.expect("should assemble");
        assert_eq!(f.payload, data);
    }

    #[test]
    fn multi_fragment_out_of_order() {
        let mut asm = FrameAssembler::new();
        let data: Vec<u8> = (0..3000).map(|i| (i % 253) as u8).collect();
        let mut parts = frag(&data, 9, false, 1000);
        // 打乱顺序
        parts.reverse();

        let mut result = None;
        for p in &parts {
            if let Some(f) = asm.push(p, 0) {
                result = Some(f);
            }
        }
        let f = result.expect("应该能在乱序下重组");
        assert_eq!(f.payload, data, "乱序重组必须保持原始字节顺序");
    }

    #[test]
    fn missing_fragment_never_completes() {
        let mut asm = FrameAssembler::new();
        let data = vec![1u8; 3000];
        let parts = frag(&data, 3, false, 1000);
        // 故意跳过中间一片
        let _ = asm.push(&parts[0], 0);
        let _ = asm.push(&parts[2], 0);
        assert_eq!(asm.pending(), 1);
    }

    #[test]
    fn duplicate_fragment_ignored() {
        let mut asm = FrameAssembler::new();
        let data = vec![1u8; 2500];
        let parts = frag(&data, 4, false, 1000);

        // 重复推同一片不应导致计数错误
        let _ = asm.push(&parts[0], 0);
        let _ = asm.push(&parts[0], 0);
        let _ = asm.push(&parts[1], 0);
        let frame = asm.push(&parts[2], 0);
        assert!(frame.is_some(), "重复分片不应破坏重组");
    }

    #[test]
    fn keyframe_evicts_older_frames() {
        let mut asm = FrameAssembler::new();
        // 先塞几个未完成的老帧
        let old = frag(&vec![0u8; 3000], 1, false, 1000);
        let _ = asm.push(&old[0], 0);
        assert_eq!(asm.pending(), 1);

        // 关键帧到达，应清掉老帧
        let key = frag(&vec![0u8; 100], 10, true, 1000);
        let f = asm.push(&key[0], 0).unwrap();
        assert!(f.is_keyframe);
        assert_eq!(asm.pending(), 0, "关键帧应清除旧的非关键帧");
    }

    #[test]
    fn capacity_limit_enforced() {
        let mut asm = FrameAssembler::new();
        // 制造 40 个不同帧的首片（都不完整）
        for id in 1..=40u32 {
            let parts = frag(&vec![0u8; 3000], id, false, 1000);
            let _ = asm.push(&parts[0], 0);
        }
        assert!(asm.pending() <= asm.max_frames, "缓冲帧数必须有上限");
        assert!(asm.stats().dropped_overflow > 0);
    }

    #[test]
    fn timeout_cleanup() {
        let mut asm = FrameAssembler::new();
        let parts = frag(&vec![0u8; 3000], 1, false, 1000);
        let _ = asm.push(&parts[0], 0);
        assert_eq!(asm.pending(), 1);

        asm.cleanup(500); // 超过 200ms
        assert_eq!(asm.pending(), 0);
    }

    #[test]
    fn late_old_frame_dropped() {
        let mut asm = FrameAssembler::new();
        // 先完整交付帧 10
        let f10 = frag(&vec![1u8; 50], 10, true, 1200);
        asm.push(&f10[0], 0).unwrap();

        // 帧 5 迟到，应被丢弃
        let f5 = frag(&vec![2u8; 50], 5, false, 1200);
        assert!(asm.push(&f5[0], 0).is_none(), "过期帧应被丢弃");
    }

    #[test]
    fn oversized_frame_rejected_by_fragmenter() {
        let frag = FrameFragmenter::new(64);
        // 64 字节/片，需要超过 1024 片 → payload > 65536
        let huge = vec![0u8; 70_000];
        let parts = frag.fragment(1, 0, MediaKind::Video, true, &huge);
        assert!(parts.is_empty(), "超上限的帧应被拒绝而非产生海量分片");
    }

    #[test]
    fn empty_payload_produces_nothing() {
        let parts = FrameFragmenter::default_sized().fragment(1, 0, MediaKind::Video, true, &[]);
        assert!(parts.is_empty());
    }

    #[test]
    fn fragment_flags_correct() {
        let data = vec![0u8; 2500];
        let parts = FrameFragmenter::new(1000).fragment(1, 55, MediaKind::Video, true, &data);
        assert_eq!(parts.len(), 3);

        let h0 = FragmentHeader::decode(&parts[0]).unwrap().0;
        let h1 = FragmentHeader::decode(&parts[1]).unwrap().0;
        let h2 = FragmentHeader::decode(&parts[2]).unwrap().0;

        assert!(h0.frame.flags & flags::FIRST != 0);
        assert!(h0.frame.flags & flags::LAST == 0);
        assert!(h1.frame.flags & flags::FIRST == 0);
        assert!(h1.frame.flags & flags::LAST == 0);
        assert!(h2.frame.flags & flags::LAST != 0);
        assert!(h0.frame.is_keyframe());
        assert_eq!(h0.frame.timestamp_ms, 55);
        assert_eq!(h0.frame.fragment_count, 3);
    }

    #[test]
    fn audio_flag_set_for_non_video() {
        let parts =
            FrameFragmenter::default_sized().fragment(1, 0, MediaKind::MicUp, false, &[0u8; 100]);
        let h = FragmentHeader::decode(&parts[0]).unwrap().0;
        assert!(h.frame.is_audio());
        assert!(!h.frame.is_keyframe());
    }

    #[test]
    fn corrupted_datagram_returns_none() {
        let mut asm = FrameAssembler::new();
        assert!(asm.push(&[0xFFu8; 5], 0).is_none());
        assert!(asm.push(&[], 0).is_none());
    }

    #[test]
    fn stats_track_completion() {
        let mut asm = FrameAssembler::new();
        for id in 1..=3u32 {
            let parts = frag(&vec![0u8; 100], id, true, 1200);
            asm.push(&parts[0], 0).unwrap();
        }
        assert_eq!(asm.stats().completed, 3);
    }
}
