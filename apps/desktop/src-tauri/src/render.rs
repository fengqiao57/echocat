//! 媒体渲染编排：解码 + Opus 解码 + 音视频同步
//!
//! 把「解码后的音视频」按同步策略送到输出。
//!
//! # 为什么单独一层
//!
//! `pipeline` 负责网络与重组，`output` 负责写系统设备，
//! 中间这一层负责决定「这一帧该播还是该丢」。
//! 三者职责分离后，同步策略可以独立测试（不需要真实设备）。

use std::collections::VecDeque;

use linkcast_core::sync::{AvSync, SyncAction};

use crate::engine::OutputFrame;
use crate::speaker::SpeakerStats;

/// 渲染器统计。
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderStats {
    pub video_played: u64,
    pub video_dropped: u64,
    pub video_waited: u64,
    pub video_seeks: u64,
    pub audio_frames: u64,
    pub audio_concealed: u64,
    pub sync_skew_ms: i64,
}

/// 音频播放队列（带丢包隐藏）。
///
/// 音频不做同步丢弃——一旦丢了就听着断。丢包由 Opus PLC 补偿。
pub struct AudioRenderQueue {
    queue: VecDeque<Vec<i16>>,
    /// 最大缓冲帧数。20ms 一帧，10 帧 = 200ms
    max_frames: usize,
    /// 连续空读次数（用于触发 PLC）
    starved: u32,
    concealed: u64,
}

impl AudioRenderQueue {
    pub fn new() -> Self {
        Self {
            queue: VecDeque::with_capacity(16),
            max_frames: 10,
            starved: 0,
            concealed: 0,
        }
    }

    pub fn push(&mut self, pcm: Vec<i16>) {
        if self.queue.len() >= self.max_frames {
            // 积压过多：丢最旧的，避免延迟累积
            self.queue.pop_front();
        }
        self.queue.push_back(pcm);
        self.starved = 0;
    }

    pub fn pop(&mut self) -> Option<Vec<i16>> {
        self.queue.pop_front()
    }

    /// 报告一次「需要播放但没有数据」。
    ///
    /// 返回 true 表示应触发丢包隐藏（生成补偿音频）。
    pub fn note_starvation(&mut self) -> bool {
        self.starved += 1;
        // 空读超过 2 次才触发 PLC，避免偶发抖动就插补偿音
        if self.starved > 2 {
            self.concealed += 1;
            true
        } else {
            false
        }
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn concealed(&self) -> u64 {
        self.concealed
    }
}

impl Default for AudioRenderQueue {
    fn default() -> Self {
        Self::new()
    }
}

/// 渲染器：决定每帧的音视频去向。
pub struct Renderer {
    sync: AvSync,
    audio_queue: AudioRenderQueue,
    stats: RenderStats,
    /// 是否等待关键帧（视频严重错位后需等关键帧才能恢复）
    waiting_keyframe: bool,
}

impl Renderer {
    pub fn new() -> Self {
        Self {
            sync: AvSync::new(),
            audio_queue: AudioRenderQueue::new(),
            stats: RenderStats::default(),
            waiting_keyframe: false,
        }
    }

    pub fn sync(&self) -> &AvSync {
        &self.sync
    }

    pub fn sync_mut(&mut self) -> &mut AvSync {
        &mut self.sync
    }

    pub fn audio_queue_mut(&mut self) -> &mut AudioRenderQueue {
        &mut self.audio_queue
    }

    /// 处理一帧视频。返回是否应输出（true = 送去 OBS）。
    pub fn on_video(&mut self, timestamp_ms: u32, is_keyframe: bool) -> bool {
        // 等待关键帧期间：丢弃所有非关键帧
        if self.waiting_keyframe {
            if is_keyframe {
                self.waiting_keyframe = false;
                // 关键帧可以立即重建同步
                self.stats.video_played += 1;
                return true;
            }
            self.stats.video_dropped += 1;
            return false;
        }

        let action = self.sync.decide(timestamp_ms, is_keyframe);
        self.update_skew(timestamp_ms);

        match action {
            SyncAction::Play => {
                self.stats.video_played += 1;
                true
            }
            SyncAction::Drop => {
                self.stats.video_dropped += 1;
                false
            }
            SyncAction::Wait => {
                // 视频超前：本实现选择「丢弃」而非阻塞等待，
                // 因为阻塞会让解码线程堆积延迟。
                // 丢一帧的观感损失远小于延迟累积。
                self.stats.video_waited += 1;
                self.stats.video_dropped += 1;
                false
            }
            SyncAction::SeekKeyframe => {
                self.stats.video_seeks += 1;
                self.stats.video_dropped += 1;
                self.waiting_keyframe = true;
                false
            }
        }
    }

    /// 处理一块音频 PCM。进入播放队列。
    pub fn on_audio(&mut self, timestamp_ms: u32, pcm: Vec<i16>) {
        self.sync.on_audio(timestamp_ms);
        self.audio_queue.push(pcm);
        self.stats.audio_frames += 1;
    }

    /// 音频需要输出时调用。返回要播放的 PCM。
    pub fn pull_audio(&mut self) -> Option<Vec<i16>> {
        if let Some(pcm) = self.audio_queue.pop() {
            return Some(pcm);
        }
        if self.audio_queue.note_starvation() {
            self.stats.audio_concealed += 1;
        }
        None
    }

    fn update_skew(&mut self, video_ts: u32) {
        if let Some(skew) = self.sync.clock().skew(video_ts) {
            self.stats.sync_skew_ms = skew;
        }
    }

    pub fn stats(&self) -> RenderStats {
        RenderStats {
            video_seeks: self.sync.stats().seeks,
            ..self.stats
        }
    }

    pub fn reset(&mut self) {
        self.sync.reset();
        self.audio_queue = AudioRenderQueue::new();
        self.stats = RenderStats::default();
        self.waiting_keyframe = false;
    }
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

/// 把引擎输出分派到渲染器。
pub fn dispatch(renderer: &mut Renderer, frame: OutputFrame) -> Option<RenderedOutput> {
    match frame {
        OutputFrame::Video(v) => {
            if renderer.on_video(v.timestamp_ms, v.is_keyframe) {
                Some(RenderedOutput::Video(v))
            } else {
                None
            }
        }
        OutputFrame::Audio(data) => {
            // 音频此时还是 Opus 编码的，解码在 decode 层完成
            let _ = data;
            None
        }
    }
}

/// 渲染器输出的内容。
pub enum RenderedOutput {
    Video(crate::engine::VideoFrame),
}

/// 合并扬声器统计（用于 UI 显示）。
pub fn merge_speaker_stats(a: SpeakerStats, b: SpeakerStats) -> SpeakerStats {
    SpeakerStats {
        captured_chunks: a.captured_chunks + b.captured_chunks,
        frames_sent: a.frames_sent + b.frames_sent,
        frames_dropped: a.frames_dropped + b.frames_dropped,
        bytes_sent: a.bytes_sent + b.bytes_sent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_video_when_no_audio_yet() {
        let mut r = Renderer::new();
        // 还没音频，视频应先播
        assert!(r.on_video(1000, true));
        assert!(r.on_video(1033, false));
        assert_eq!(r.stats().video_played, 2);
    }

    #[test]
    fn drops_late_video_after_audio_sync() {
        let mut r = Renderer::new();
        r.on_audio(10_000, vec![0i16; 960]);
        // 视频落后 300ms
        assert!(!r.on_video(9_700, false), "落后视频应被丢弃");
        assert_eq!(r.stats().video_dropped, 1);
    }

    #[test]
    fn plays_synced_video() {
        let mut r = Renderer::new();
        r.on_audio(10_000, vec![0i16; 960]);
        assert!(r.on_video(10_000, false));
        assert_eq!(r.stats().video_played, 1);
    }

    #[test]
    fn seeks_and_waits_keyframe() {
        let mut r = Renderer::new();
        r.on_audio(10_000, vec![0i16; 960]);

        // 严重落后 → 触发 seek
        assert!(!r.on_video(9_000, false));
        assert_eq!(r.stats().video_seeks, 1);

        // 等待关键帧期间，普通帧一律丢
        assert!(!r.on_video(10_010, false));
        assert!(!r.on_video(10_020, false));

        // 关键帧到达 → 恢复
        assert!(r.on_video(10_030, true));
        // 之后正常帧也能播
        assert!(r.on_video(10_035, false));
    }

    #[test]
    fn audio_queue_bounded() {
        let mut r = Renderer::new();
        for i in 0..20 {
            r.on_audio(i * 20, vec![0i16; 960]);
        }
        assert!(
            r.audio_queue_mut().len() <= 10,
            "音频队列应有上限，实际 {}",
            r.audio_queue_mut().len()
        );
    }

    #[test]
    fn audio_pull_in_order() {
        let mut r = Renderer::new();
        r.on_audio(0, vec![1i16; 960]);
        r.on_audio(20, vec![2i16; 960]);

        assert_eq!(r.pull_audio().unwrap()[0], 1);
        assert_eq!(r.pull_audio().unwrap()[0], 2);
        assert!(r.pull_audio().is_none());
    }

    #[test]
    fn concealment_after_starvation() {
        let mut q = AudioRenderQueue::new();
        // 前两次空读不触发
        assert!(!q.note_starvation());
        assert!(!q.note_starvation());
        // 第三次触发
        assert!(q.note_starvation());
        assert_eq!(q.concealed(), 1);
    }

    #[test]
    fn starvation_resets_on_push() {
        let mut q = AudioRenderQueue::new();
        q.note_starvation();
        q.note_starvation();
        q.push(vec![0i16; 960]);
        // 重置后需重新计数
        assert!(!q.note_starvation());
        assert!(!q.note_starvation());
    }

    #[test]
    fn reset_clears_state() {
        let mut r = Renderer::new();
        r.on_audio(1000, vec![0i16; 960]);
        r.on_video(1000, true);
        r.reset();
        assert_eq!(r.stats().video_played, 0);
        assert!(r.audio_queue_mut().is_empty());
    }

    #[test]
    fn skew_reported() {
        let mut r = Renderer::new();
        r.on_audio(10_000, vec![0i16; 960]);
        r.on_video(10_050, false);
        let skew = r.stats().sync_skew_ms;
        assert!(skew.abs() < 200, "偏差记录应合理，实际 {skew}");
    }
}
