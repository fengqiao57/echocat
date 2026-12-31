//! 包头定义
//!
//! 设计原则：
//! - **固定长度、小端序**：解析不用分配，直接按偏移取值
//! - **无压缩编码**：视频包一秒钟几百个，省几个字节不值得冒 CPU 风险
//! - **向前兼容**：用 flags 位而非版本号分支

use std::time::{SystemTime, UNIX_EPOCH};

/// 媒体类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MediaKind {
    /// 手机摄像头画面（手机 → 电脑）
    Video = 0,
    /// 手机麦克风（手机 → 电脑）
    MicUp = 1,
    /// 电脑系统声音（电脑 → 手机）
    SpeakerDown = 2,
}

impl MediaKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Video),
            1 => Some(Self::MicUp),
            2 => Some(Self::SpeakerDown),
            _ => None,
        }
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }
}

/// 分片标志位。
pub mod flags {
    /// 该帧的第一个分片
    pub const FIRST: u8 = 0b0000_0001;
    /// 该帧的最后一个分片
    pub const LAST: u8 = 0b0000_0010;
    /// 该帧是关键帧（I 帧）。接收端可据此决定是否立即丢弃旧数据
    pub const KEYFRAME: u8 = 0b0000_0100;
    /// 该分片是 FEC 冗余分片而非原始数据
    pub const FEC: u8 = 0b0000_1000;
    /// 该帧是纯音频（无需等待凑齐即可播放）
    pub const AUDIO: u8 = 0b0001_0000;
}

/// 帧级头信息。逻辑上属于「帧」，但每个分片都携带，
/// 这样即使首片丢了，其余分片仍能推算出帧属性。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    /// 帧序号。单调递增，用于检测丢帧与重组排序。
    pub frame_id: u32,
    /// 采集时间戳（毫秒，发送端单调时钟）。
    /// 用于接收端计算端到端延迟与音画同步。
    pub timestamp_ms: u32,
    /// 该帧分片总数
    pub fragment_count: u16,
    pub media: MediaKind,
    pub flags: u8,
}

impl FrameHeader {
    pub fn is_keyframe(&self) -> bool {
        self.flags & flags::KEYFRAME != 0
    }

    pub fn is_audio(&self) -> bool {
        self.flags & flags::AUDIO != 0
    }

    /// 计算从采集到现在的延迟（毫秒）。
    ///
    /// 注意：两端时钟不同步，这里只能算「同一端内的相对时间」。
    /// 真正的端到端延迟需要 RTCP 式的往返测量，见 `jitter` 模块。
    pub fn age_ms(&self, now_ms: u32) -> u32 {
        now_ms.saturating_sub(self.timestamp_ms)
    }
}

/// 分片头。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FragmentHeader {
    pub frame: FrameHeader,
    /// 本分片在该帧内的序号（0 起）
    pub fragment_index: u16,
    /// 本分片的数据长度
    pub data_len: u16,
}

/// 线格式（16 字节）：
///
/// ```text
/// 偏移  长度  字段
///  0     4     frame_id        (u32 LE)
///  4     4     timestamp_ms    (u32 LE)
///  8     2     fragment_index  (u16 LE)
/// 10     2     fragment_count  (u16 LE)
/// 12     2     data_len        (u16 LE)
/// 14     1     media           (u8)
/// 15     1     flags           (u8)
/// ```
pub const WIRE_LEN: usize = 16;

impl FragmentHeader {
    /// 序列化为 16 字节。
    pub fn encode(&self) -> [u8; WIRE_LEN] {
        let mut buf = [0u8; WIRE_LEN];
        buf[0..4].copy_from_slice(&self.frame.frame_id.to_le_bytes());
        buf[4..8].copy_from_slice(&self.frame.timestamp_ms.to_le_bytes());
        buf[8..10].copy_from_slice(&self.fragment_index.to_le_bytes());
        buf[10..12].copy_from_slice(&self.frame.fragment_count.to_le_bytes());
        buf[12..14].copy_from_slice(&self.data_len.to_le_bytes());
        buf[14] = self.frame.media.as_u8();
        buf[15] = self.frame.flags;
        buf
    }

    /// 从字节解析。返回 (header, 数据偏移)。
    ///
    /// 任何字段越界都返回 None，调用方直接丢包——无效包不值得记日志。
    pub fn decode(buf: &[u8]) -> Option<(Self, usize)> {
        if buf.len() < WIRE_LEN {
            return None;
        }

        let frame_id = u32::from_le_bytes(buf[0..4].try_into().ok()?);
        let timestamp_ms = u32::from_le_bytes(buf[4..8].try_into().ok()?);
        let fragment_index = u16::from_le_bytes(buf[8..10].try_into().ok()?);
        let fragment_count = u16::from_le_bytes(buf[10..12].try_into().ok()?);
        let data_len = u16::from_le_bytes(buf[12..14].try_into().ok()?);
        let media = MediaKind::from_u8(buf[14])?;
        let flags = buf[15];

        // 一致性校验：防止畸形包导致后续索引越界。
        //
        // FEC 冗余片的 fragment_index 从 fragment_count 起编号
        // （total + 组号），所以 FEC 包的索引上限更高。
        // 上限取 2 倍 + 64 组，足够覆盖任意分组配置，同时仍能挡住畸形数据。
        let is_fec = flags & crate::packet::flags::FEC != 0;
        let index_limit = if is_fec {
            (fragment_count as usize)
                .saturating_mul(2)
                .saturating_add(64)
        } else {
            fragment_count as usize
        };

        if fragment_count == 0
            || fragment_count as usize > crate::MAX_FRAGMENTS_PER_FRAME
            || fragment_index as usize >= index_limit
        {
            return None;
        }
        if data_len == 0 || data_len as usize > crate::MAX_FRAGMENT_DATA {
            return None;
        }
        let end = WIRE_LEN + data_len as usize;
        if end > buf.len() {
            return None;
        }

        Some((
            Self {
                frame: FrameHeader {
                    frame_id,
                    timestamp_ms,
                    fragment_count,
                    media,
                    flags,
                },
                fragment_index,
                data_len,
            },
            WIRE_LEN,
        ))
    }
}

/// 构造 datagram 的便捷函数。
pub struct Datagram;

impl Datagram {
    pub fn build(header: FragmentHeader, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(WIRE_LEN + data.len());
        out.extend_from_slice(&header.encode());
        out.extend_from_slice(data);
        out
    }
}

/// 当前单调毫秒时间戳，用于打时间戳。
///
/// 用 `Instant` 不行（跨进程无意义），用 `SystemTime` 会有跳变风险。
/// 实际生产建议用 `Instant` 的进程内相对时间 + 一次握手对齐。
/// 这里提供 wall clock 版本作为默认实现。
pub fn now_ms() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u32)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_header() -> FragmentHeader {
        FragmentHeader {
            frame: FrameHeader {
                frame_id: 12345,
                timestamp_ms: 1_700_000_000,
                fragment_count: 42,
                media: MediaKind::Video,
                flags: flags::FIRST | flags::KEYFRAME,
            },
            fragment_index: 7,
            data_len: 1000,
        }
    }

    #[test]
    fn header_roundtrip() {
        let h = sample_header();
        // 用完整 datagram 测试，decode 需要校验 data_len 与缓冲区长度一致
        let data = vec![0x5Au8; h.data_len as usize];
        let dg = Datagram::build(h, &data);
        assert_eq!(dg.len(), WIRE_LEN + h.data_len as usize);

        let (decoded, offset) = FragmentHeader::decode(&dg).unwrap();
        assert_eq!(decoded, h);
        assert_eq!(offset, WIRE_LEN);
    }

    #[test]
    fn decode_rejects_short_buffer() {
        assert!(FragmentHeader::decode(&[0u8; 10]).is_none());
        assert!(FragmentHeader::decode(&[]).is_none());
    }

    #[test]
    fn decode_rejects_invalid_media_kind() {
        let mut bytes = sample_header().encode();
        bytes[14] = 99;
        assert!(FragmentHeader::decode(&bytes).is_none());
    }

    #[test]
    fn decode_rejects_index_out_of_range() {
        // 非 FEC 包：index 必须小于 fragment_count
        let mut h = sample_header();
        h.frame.flags = 0; // 清除 FEC 标志
        h.fragment_index = 42; // == count，越界
        assert!(FragmentHeader::decode(&h.encode()).is_none());
    }

    #[test]
    fn decode_accepts_fec_index_beyond_count() {
        // FEC 冗余片的 index 从 count 起编号，必须被接受
        let mut h = sample_header();
        h.frame.flags = flags::FEC;
        h.fragment_index = 45; // 42 + 3，合法 FEC 索引
        let data = vec![0u8; h.data_len as usize];
        let dg = Datagram::build(h, &data);
        assert!(FragmentHeader::decode(&dg).is_some());
    }

    #[test]
    fn decode_rejects_zero_count() {
        let mut h = sample_header();
        h.frame.fragment_count = 0;
        h.fragment_index = 0;
        assert!(FragmentHeader::decode(&h.encode()).is_none());
    }

    #[test]
    fn decode_rejects_oversized_data_len() {
        let mut h = sample_header();
        h.data_len = (crate::MAX_FRAGMENT_DATA + 1) as u16;
        // 构造一个足够长的 buffer 让长度校验生效
        let mut bytes = h.encode().to_vec();
        bytes.resize(WIRE_LEN + h.data_len as usize, 0);
        assert!(FragmentHeader::decode(&bytes).is_none());
    }

    #[test]
    fn decode_rejects_truncated_payload() {
        let h = sample_header();
        let mut bytes = h.encode().to_vec();
        // 声明 1000 字节但只给 10 字节
        bytes.extend_from_slice(&[0u8; 10]);
        assert!(FragmentHeader::decode(&bytes).is_none());
    }

    #[test]
    fn media_kind_roundtrip() {
        for k in [MediaKind::Video, MediaKind::MicUp, MediaKind::SpeakerDown] {
            assert_eq!(MediaKind::from_u8(k.as_u8()), Some(k));
        }
        assert_eq!(MediaKind::from_u8(7), None);
    }

    #[test]
    fn keyframe_flag() {
        let mut h = sample_header();
        assert!(h.frame.is_keyframe());
        h.frame.flags = flags::FIRST;
        assert!(!h.frame.is_keyframe());
    }

    #[test]
    fn age_clamps_at_zero() {
        let h = sample_header();
        assert_eq!(h.frame.age_ms(1_700_000_100), 100);
        // 时钟回拨时不 panic，返回 0
        assert_eq!(h.frame.age_ms(1_699_999_000), 0);
    }

    #[test]
    fn datagram_build_matches_length() {
        let h = sample_header();
        let data = vec![0xAB; 1000];
        let dg = Datagram::build(h, &data);
        assert_eq!(dg.len(), WIRE_LEN + 1000);
        assert_eq!(&dg[WIRE_LEN..], &data[..]);
    }
}
