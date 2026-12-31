//! 媒体引擎：把传输层、音频层、视频层组装成可用的管线
//!
//! # 数据流
//!
//! ```text
//! 接收方向（手机 → 电脑）
//!   UDP 视频包 → MediaReceiver → H.264 解码 → NV12 → OBS 虚拟摄像头
//!   UDP 音频包 → MediaReceiver → Opus 解码 → PCM → VB-Cable 写入
//!
//! 发送方向（电脑 → 手机）
//!   系统回环 → LoopbackCapture → PCM → Opus 编码 → UDP 音频包
//! ```
//!
//! # 线程模型
//!
//! WASAPI 与共享内存都要求「同一线程创建与使用」，因此：
//! - 视频输出线程：独占 ObsVirtualCam
//! - 音频输出线程：独占 VirtualMicWriter
//! - 音频采集线程：独占 LoopbackCapture
//! - 网络线程：tokio 任务
//!
//! 线程之间通过有界 channel 传递数据。**必须是有界的**——
//! 无界队列在解码跟不上时会无限增长，最终 OOM。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use linkcast_transport::packet::MediaKind;
use linkcast_transport::receiver::{MediaReceiver, ReceiverStats};

/// 一帧待输出的视频。
pub struct VideoFrame {
    /// 编码后的 H.264 数据（Annex-B，含 SPS/PPS）
    pub data: Vec<u8>,
    pub timestamp_ms: u32,
    pub is_keyframe: bool,
}

/// 一段待输出的音频 PCM（16bit 单声道 48kHz）。
pub struct AudioChunk {
    pub pcm: Vec<i16>,
}

/// 引擎运行统计。
#[derive(Debug, Default)]
pub struct EngineStats {
    pub video_frames_in: AtomicU64,
    pub video_frames_out: AtomicU64,
    pub video_frames_dropped: AtomicU64,
    pub audio_frames_in: AtomicU64,
    pub audio_frames_out: AtomicU64,
    pub audio_frames_dropped: AtomicU64,
    pub bytes_in: AtomicU64,
    pub decode_errors: AtomicU64,
}

impl EngineStats {
    pub fn snapshot(&self) -> StatsSnapshot {
        StatsSnapshot {
            video_frames_in: self.video_frames_in.load(Ordering::Relaxed),
            video_frames_out: self.video_frames_out.load(Ordering::Relaxed),
            video_frames_dropped: self.video_frames_dropped.load(Ordering::Relaxed),
            audio_frames_in: self.audio_frames_in.load(Ordering::Relaxed),
            audio_frames_out: self.audio_frames_out.load(Ordering::Relaxed),
            audio_frames_dropped: self.audio_frames_dropped.load(Ordering::Relaxed),
            bytes_in: self.bytes_in.load(Ordering::Relaxed),
            decode_errors: self.decode_errors.load(Ordering::Relaxed),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct StatsSnapshot {
    pub video_frames_in: u64,
    pub video_frames_out: u64,
    pub video_frames_dropped: u64,
    pub audio_frames_in: u64,
    pub audio_frames_out: u64,
    pub audio_frames_dropped: u64,
    pub bytes_in: u64,
    pub decode_errors: u64,
}

/// 引擎控制句柄。所有线程共享。
#[derive(Clone)]
pub struct EngineControl {
    running: Arc<AtomicBool>,
    pub stats: Arc<EngineStats>,
}

impl EngineControl {
    pub fn new() -> Self {
        Self {
            running: Arc::new(AtomicBool::new(true)),
            stats: Arc::new(EngineStats::default()),
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    /// 请求停止。所有线程应在下一个循环迭代检查此标志并退出。
    pub fn stop(&self) {
        self.running.store(false, Ordering::Relaxed);
    }

    pub fn stats(&self) -> StatsSnapshot {
        self.stats.snapshot()
    }
}

impl Default for EngineControl {
    fn default() -> Self {
        Self::new()
    }
}

/// 网络接收循环的状态。
///
/// 从 UDP 收包 → 重组 → 分流到视频/音频队列。
pub struct ReceiveLoop {
    receiver: MediaReceiver,
    control: EngineControl,
    /// 上次 poll 的时间，用于周期性 tick
    last_tick_ms: u64,
}

impl ReceiveLoop {
    pub fn new(control: EngineControl) -> Self {
        Self {
            receiver: MediaReceiver::new(),
            control,
            last_tick_ms: 0,
        }
    }

    /// 处理一个收到的 datagram。返回需要输出的帧。
    pub fn on_datagram(&mut self, data: &[u8], now_ms: u64) -> Vec<OutputFrame> {
        self.control
            .stats
            .bytes_in
            .fetch_add(data.len() as u64, Ordering::Relaxed);

        self.receiver.on_datagram(data, now_ms);

        let mut out = Vec::new();

        // 每 10ms 做一次维护，避免过于频繁
        if now_ms.saturating_sub(self.last_tick_ms) >= 10 {
            self.receiver.tick(now_ms, true);
            self.last_tick_ms = now_ms;
        }

        while let Some(frame) = self.receiver.poll(now_ms) {
            match frame.media {
                MediaKind::Video => {
                    self.control
                        .stats
                        .video_frames_in
                        .fetch_add(1, Ordering::Relaxed);
                    out.push(OutputFrame::Video(VideoFrame {
                        data: frame.payload,
                        timestamp_ms: frame.timestamp_ms,
                        is_keyframe: frame.is_keyframe,
                    }));
                }
                MediaKind::MicUp => {
                    self.control
                        .stats
                        .audio_frames_in
                        .fetch_add(1, Ordering::Relaxed);
                    out.push(OutputFrame::Audio(frame.payload));
                }
                MediaKind::SpeakerDown => {
                    // 电脑端不接收 SpeakerDown，这是发给手机的
                }
            }
        }

        out
    }

    pub fn stats(&self) -> ReceiverStats {
        self.receiver.stats()
    }

    pub fn jitter_depth(&self) -> u32 {
        self.receiver.jitter_depth_ms()
    }
}

/// 接收循环的产出。
pub enum OutputFrame {
    Video(VideoFrame),
    /// Opus 编码的音频包
    Audio(Vec<u8>),
}

/// 有界队列：满了就丢最旧的。
///
/// 这是实时音视频的正确行为：
/// 排队会让延迟无界增长，丢最旧的反而能保持「总是显示最新画面」。
pub struct LatestQueue<T> {
    items: std::collections::VecDeque<T>,
    capacity: usize,
    dropped: u64,
}

impl<T> LatestQueue<T> {
    pub fn new(capacity: usize) -> Self {
        Self {
            items: std::collections::VecDeque::with_capacity(capacity),
            capacity: capacity.max(1),
            dropped: 0,
        }
    }

    pub fn push(&mut self, item: T) {
        if self.items.len() >= self.capacity {
            self.items.pop_front();
            self.dropped += 1;
        }
        self.items.push_back(item);
    }

    pub fn pop(&mut self) -> Option<T> {
        self.items.pop_front()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use linkcast_transport::sender::MediaSender;

    #[test]
    fn control_starts_running() {
        let c = EngineControl::new();
        assert!(c.is_running());
        c.stop();
        assert!(!c.is_running());
    }

    #[test]
    fn latest_queue_drops_oldest() {
        let mut q = LatestQueue::new(3);
        for i in 0..5 {
            q.push(i);
        }
        assert_eq!(q.len(), 3);
        assert_eq!(q.dropped(), 2);
        // 应保留最新的三个
        assert_eq!(q.pop(), Some(2));
        assert_eq!(q.pop(), Some(3));
        assert_eq!(q.pop(), Some(4));
    }

    #[test]
    fn latest_queue_basic() {
        let mut q = LatestQueue::new(2);
        assert!(q.is_empty());
        q.push(1);
        assert_eq!(q.pop(), Some(1));
        assert!(q.pop().is_none());
    }

    #[test]
    fn latest_queue_clear() {
        let mut q = LatestQueue::new(5);
        q.push(1);
        q.push(2);
        q.clear();
        assert!(q.is_empty());
    }

    #[test]
    fn receive_loop_routes_video() {
        let ctrl = EngineControl::new();
        let mut sender = MediaSender::new();
        let payload = vec![7u8; 2000];
        let dg = sender.prepare_frame(MediaKind::Video, 1000, true, &payload);

        let mut rl = ReceiveLoop::new(ctrl.clone());
        let mut all_out = Vec::new();
        for d in &dg {
            all_out.extend(rl.on_datagram(d, 1000));
        }
        // 推进抖动缓冲
        for t in 0..300u64 {
            all_out.extend(rl.on_datagram(&[], 1000 + t));
        }

        let videos: Vec<_> = all_out
            .iter()
            .filter(|f| matches!(f, OutputFrame::Video(_)))
            .collect();
        assert_eq!(videos.len(), 1, "应路由出一帧视频");
        if let OutputFrame::Video(v) = videos[0] {
            assert_eq!(v.data.len(), payload.len());
            assert!(v.is_keyframe);
        }
        assert_eq!(ctrl.stats().video_frames_in, 1);
    }

    #[test]
    fn receive_loop_routes_audio() {
        let ctrl = EngineControl::new();
        let mut sender = MediaSender::new();
        let dg = sender.prepare_frame(MediaKind::MicUp, 500, false, &[1u8; 100]);

        let mut rl = ReceiveLoop::new(ctrl.clone());
        let mut all_out = Vec::new();
        for d in &dg {
            all_out.extend(rl.on_datagram(d, 500));
        }
        for t in 0..300u64 {
            all_out.extend(rl.on_datagram(&[], 500 + t));
        }

        let audios: Vec<_> = all_out
            .iter()
            .filter(|f| matches!(f, OutputFrame::Audio(_)))
            .collect();
        assert_eq!(audios.len(), 1, "应路由出一段音频");
        assert_eq!(ctrl.stats().audio_frames_in, 1);
        assert_eq!(ctrl.stats().video_frames_in, 0);
    }

    #[test]
    fn bytes_in_counted() {
        let ctrl = EngineControl::new();
        let mut sender = MediaSender::new();
        let dg = sender.prepare_frame(MediaKind::Video, 0, true, &[0u8; 500]);
        let total: usize = dg.iter().map(|d| d.len()).sum();

        let mut rl = ReceiveLoop::new(ctrl.clone());
        for d in &dg {
            rl.on_datagram(d, 0);
        }
        assert_eq!(ctrl.stats().bytes_in, total as u64);
    }

    #[test]
    fn malformed_does_not_crash() {
        let ctrl = EngineControl::new();
        let mut rl = ReceiveLoop::new(ctrl);
        let out = rl.on_datagram(&[0xFF; 3], 0);
        assert!(out.is_empty());
    }
}
