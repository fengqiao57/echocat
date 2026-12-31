//! 媒体发送端
//!
//! 把编码后的帧切成 datagram 并发出去，附带按需生成 FEC。

use crate::fec;
use crate::fragment::FrameFragmenter;
use crate::packet::{flags, MediaKind};

/// 发送端统计。
#[derive(Debug, Clone, Copy, Default)]
pub struct SenderStats {
    pub frames_sent: u64,
    pub fragments_sent: u64,
    pub fec_sent: u64,
    pub bytes_sent: u64,
    pub frames_dropped_oversized: u64,
}

/// 媒体发送端。
///
/// 与具体网络实现解耦：只产出 datagram 列表，由调用方决定怎么发。
/// 这样既可以用 tokio UdpSocket，也可以用系统 sendto，便于测试与移植。
pub struct MediaSender {
    next_frame_id: u32,
    fragmenter: FrameFragmenter,
    fec_group_size: usize,
    enable_fec: bool,
    stats: SenderStats,
}

impl MediaSender {
    pub fn new() -> Self {
        Self {
            next_frame_id: 1,
            fragmenter: FrameFragmenter::default_sized(),
            fec_group_size: fec::DEFAULT_GROUP_SIZE,
            enable_fec: true,
            stats: SenderStats::default(),
        }
    }

    /// 关闭 FEC。
    ///
    /// 网络很好时可以关掉省 12.5% 带宽；丢包明显时再打开。
    pub fn set_fec_enabled(&mut self, on: bool) {
        self.enable_fec = on;
    }

    pub fn set_fec_group_size(&mut self, size: usize) {
        self.fec_group_size = size.clamp(2, 64);
    }

    pub fn stats(&self) -> SenderStats {
        self.stats
    }

    /// 编码一帧为待发送的 datagram 列表。
    ///
    /// 返回的 Vec 可直接依次 `send_to`。FEC 冗余片排在原始片之后，
    /// 这样接收端能先拿到原始数据（若网络临时拥塞，原始片优先）。
    pub fn prepare_frame(
        &mut self,
        media: MediaKind,
        timestamp_ms: u32,
        is_keyframe: bool,
        payload: &[u8],
    ) -> Vec<Vec<u8>> {
        if payload.is_empty() {
            return Vec::new();
        }

        let frame_id = self.next_frame_id;
        let parts = self
            .fragmenter
            .fragment(frame_id, timestamp_ms, media, is_keyframe, payload);

        if parts.is_empty() {
            // 帧过大被拒
            self.stats.frames_dropped_oversized += 1;
            // 仍然推进 frame_id，让接收端知道有一帧被跳过
            self.next_frame_id = self.next_frame_id.wrapping_add(1);
            return Vec::new();
        }

        self.next_frame_id = self.next_frame_id.wrapping_add(1);
        self.stats.frames_sent += 1;

        let mut out: Vec<Vec<u8>> = Vec::with_capacity(parts.len() + 4);
        let mut bytes = 0usize;
        for p in &parts {
            bytes += p.len();
        }
        out.extend(parts);
        self.stats.fragments_sent += out.len() as u64;

        if self.enable_fec && out.len() > 2 {
            // 从原始 datagram 中解析出净数据，生成冗余
            let payloads: Vec<Vec<u8>> = out
                .iter()
                .filter_map(|dg| {
                    let (h, off) = crate::packet::FragmentHeader::decode(dg)?;
                    Some(dg[off..off + h.data_len as usize].to_vec())
                })
                .collect();

            let redundant = fec::encode_groups(&payloads, self.fec_group_size);
            let total = out.len() as u16;
            for (idx, data) in redundant {
                // 冗余片使用与原始片相同的帧头，但设置 FEC 标志
                let header = crate::packet::FragmentHeader {
                    frame: crate::packet::FrameHeader {
                        frame_id,
                        timestamp_ms,
                        // 注意：fragment_count 仍报原始片数，
                        // 接收端用 idx >= count 识别冗余片
                        fragment_count: total,
                        media,
                        flags: flags::FEC | if is_keyframe { flags::KEYFRAME } else { 0 },
                    },
                    fragment_index: idx,
                    data_len: data.len() as u16,
                };
                // 冗余片可能超过常规分片上限，这里放行——
                // 冗余片长度 = 该组最长原始片长度，不会超过 MAX_FRAGMENT_DATA
                if data.len() > crate::MAX_FRAGMENT_DATA {
                    continue;
                }
                let mut dg = Vec::with_capacity(crate::packet::WIRE_LEN + data.len());
                dg.extend_from_slice(&header.encode());
                dg.extend_from_slice(&data);
                bytes += dg.len();
                out.push(dg);
                self.stats.fec_sent += 1;
            }
        }

        self.stats.bytes_sent += bytes as u64;
        out
    }

    /// 常见的「发一帧」便捷方法：自动判断关键帧应更频繁。
    ///
    /// 返回当前 frame_id 供调用方记录。
    pub fn next_id(&self) -> u32 {
        self.next_frame_id
    }
}

impl Default for MediaSender {
    fn default() -> Self {
        Self::new()
    }
}

/// 端到端发送器：把 datagram 真正写进 socket。
///
/// 用回调而非直接依赖 tokio，好处：
/// - 本 crate 不引入异步运行时，编译更快、更易移植到非 Rust 宿主
/// - Android 端可以用 JNI 回调到 Kotlin，Windows 端用 tokio
///
/// 一次 send 失败不应中断整帧，因此失败只记日志并继续。
pub fn send_all<F, E>(datagrams: &[Vec<u8>], mut send: F) -> usize
where
    F: FnMut(&[u8]) -> Result<usize, E>,
    E: std::fmt::Debug,
{
    let mut sent = 0;
    for dg in datagrams {
        match send(dg) {
            Ok(_) => sent += 1,
            Err(e) => {
                // 单个包失败（如缓冲区满）不中断整帧，继续送剩余的
                log::debug!("发送失败: {e:?}");
            }
        }
    }
    sent
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::FragmentHeader;

    #[test]
    fn frame_id_increments() {
        let mut s = MediaSender::new();
        let id1 = s.next_id();
        s.prepare_frame(MediaKind::Video, 0, true, &[0u8; 100]);
        let id2 = s.next_id();
        assert_eq!(id2, id1 + 1);
    }

    #[test]
    fn small_frame_single_datagram() {
        let mut s = MediaSender::new();
        let dg = s.prepare_frame(MediaKind::Video, 100, true, &[7u8; 100]);
        assert_eq!(dg.len(), 1);
        let (h, _) = FragmentHeader::decode(&dg[0]).unwrap();
        assert!(h.frame.is_keyframe());
        assert_eq!(h.frame.timestamp_ms, 100);
    }

    #[test]
    fn large_frame_gets_fec() {
        let mut s = MediaSender::new();
        // 20 片左右
        let payload = vec![3u8; 20_000];
        let dg = s.prepare_frame(MediaKind::Video, 0, true, &payload);
        assert!(dg.len() > 17, "应包含原始分片 + FEC 冗余");

        let mut fec_count = 0;
        for d in &dg {
            let (h, _) = FragmentHeader::decode(d).unwrap();
            if h.frame.flags & flags::FEC != 0 {
                fec_count += 1;
            }
        }
        assert!(fec_count > 0, "应有 FEC 冗余片");
        assert_eq!(s.stats().fec_sent, fec_count as u64);
    }

    #[test]
    fn fec_can_be_disabled() {
        let mut s = MediaSender::new();
        s.set_fec_enabled(false);
        let dg = s.prepare_frame(MediaKind::Video, 0, true, &vec![0u8; 20_000]);
        for d in &dg {
            let (h, _) = FragmentHeader::decode(d).unwrap();
            assert_eq!(h.frame.flags & flags::FEC, 0);
        }
    }

    #[test]
    fn oversized_frame_dropped() {
        let mut s = MediaSender::new();
        let huge = vec![0u8; 2_000_000]; // 远超上限
        let dg = s.prepare_frame(MediaKind::Video, 0, true, &huge);
        assert!(dg.is_empty());
        assert_eq!(s.stats().frames_dropped_oversized, 1);
    }

    #[test]
    fn empty_payload_no_datagram() {
        let mut s = MediaSender::new();
        assert!(s.prepare_frame(MediaKind::Video, 0, true, &[]).is_empty());
        assert_eq!(s.stats().frames_sent, 0);
    }

    #[test]
    fn stats_accumulate() {
        let mut s = MediaSender::new();
        s.prepare_frame(MediaKind::Video, 0, true, &[0u8; 100]);
        s.prepare_frame(MediaKind::MicUp, 20, false, &[0u8; 200]);
        assert_eq!(s.stats().frames_sent, 2);
        assert!(s.stats().bytes_sent > 0);
    }

    #[test]
    fn audio_frame_marked_audio() {
        let mut s = MediaSender::new();
        let dg = s.prepare_frame(MediaKind::MicUp, 0, false, &[0u8; 100]);
        let (h, _) = FragmentHeader::decode(&dg[0]).unwrap();
        assert!(h.frame.is_audio());
        assert_eq!(h.frame.media, MediaKind::MicUp);
    }
}
