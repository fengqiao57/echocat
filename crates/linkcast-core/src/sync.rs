//! 音视频同步
//!
//! # 问题
//!
//! 视频和音频走两条独立通道，各自的延迟不同：
//! - 视频关键帧可达 400KB，传输耗时远大于音频包
//! - 解码耗时不同（视频解码比音频重得多）
//! - 抖动缓冲对二者施加的延迟也得独立自适应
//!
//! 结果：如果直接「收到就播」，会出现口型对不上——
//! 通常表现为声音比画面快 100-300ms，非常影响观感。
//!
//! # 解决：以音频为基准
//!
//! 人耳对音频中断极度敏感（几十毫秒就能察觉），
//! 而人眼对视频帧的抖动容忍度高得多。
//!
//! 因此业界通用做法是**音频作主时钟，视频追赶音频**：
//! - 音频收到就播，不做额外等待
//! - 视频根据时间戳与音频时钟的差值决定：正常播 / 加速播 / 丢掉
//!
//! # 具体策略
//!
//! | 视频落后音频 | 处理 |
//! |---|---|
//! | 视频早于音频 > 80ms | 等待（视频太快会显得卡顿） |
//! | 差值在 ±80ms 内 | 正常播放 |
//! | 视频落后 80~500ms | 连续丢帧追赶 |
//! | 视频落后 > 500ms | 跳到下一个关键帧 |
//!
//! 阈值理由：
//! - 80ms：接近人对口型的察觉阈值（约 80-100ms），超出才值得调整
//! - 500ms：超过则已明显错位，逐帧丢太慢，直接跳到关键帧更快恢复

use std::collections::VecDeque;
use std::time::Instant;

/// 同步容差（毫秒）。差值在此范围内视为同步，不做调整。
pub const TOLERANCE_MS: i64 = 80;

/// 超过此差值就需要跳帧（而非逐帧追赶）。
pub const CATCHUP_HARD_MS: i64 = 500;

/// 音频时钟。
///
/// 记录最近播放的音频时间戳，作为视频对齐的基准。
#[derive(Debug)]
pub struct AudioClock {
    /// 最后一次音频的时间戳（毫秒，来自发送端）
    last_ts_ms: u32,
    /// 该时间戳对应的本地时刻
    last_local: Option<Instant>,
    /// 播放速率（正常 1.0）
    rate: f64,
    /// 是否已收到过音频
    started: bool,
}

impl AudioClock {
    pub fn new() -> Self {
        Self {
            last_ts_ms: 0,
            last_local: None,
            rate: 1.0,
            started: false,
        }
    }

    /// 音频帧开始播放时调用。
    pub fn update(&mut self, ts_ms: u32) {
        self.last_ts_ms = ts_ms;
        self.last_local = Some(Instant::now());
        self.started = true;
    }

    /// 当前时刻的「音频时间」（毫秒，发送端时间轴）。
    ///
    /// 从最后一次更新的时间戳起，按真实流逝时间外推。
    pub fn now_ms(&self) -> Option<u32> {
        let local = self.last_local?;
        let elapsed = local.elapsed().as_millis() as u32;
        Some(self.last_ts_ms.wrapping_add(elapsed))
    }

    /// 视频时间戳相对音频时钟的偏差（正 = 视频超前）。
    pub fn skew(&self, video_ts_ms: u32) -> Option<i64> {
        let now = self.now_ms()?;
        Some(video_ts_ms as i64 - now as i64)
    }

    pub fn is_started(&self) -> bool {
        self.started
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    /// 轻微调整播放速率（用于平滑追赶）。
    ///
    /// 直接丢帧会造成可见的顿挫；把速率调到 1.05 或 0.95
    /// 可以在几秒内平滑消除几十毫秒的偏差而不被察觉。
    pub fn adjust_rate(&mut self, target_rate: f64) {
        self.rate = target_rate.clamp(0.90, 1.10);
    }

    pub fn reset(&mut self) {
        self.last_ts_ms = 0;
        self.last_local = None;
        self.rate = 1.0;
        self.started = false;
    }
}

impl Default for AudioClock {
    fn default() -> Self {
        Self::new()
    }
}

/// 视频帧应如何处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncAction {
    /// 直接播放
    Play,
    /// 稍等再播（视频太快）
    Wait,
    /// 丢弃该帧（视频略慢）
    Drop,
    /// 跳到下一个关键帧（严重错位）
    SeekKeyframe,
}

/// 同步控制器。
pub struct AvSync {
    clock: AudioClock,
    /// 统计
    played: u64,
    dropped: u64,
    waited: u64,
    seeks: u64,
}

impl AvSync {
    pub fn new() -> Self {
        Self {
            clock: AudioClock::new(),
            played: 0,
            dropped: 0,
            waited: 0,
            seeks: 0,
        }
    }

    pub fn clock_mut(&mut self) -> &mut AudioClock {
        &mut self.clock
    }

    pub fn clock(&self) -> &AudioClock {
        &self.clock
    }

    /// 告知音频开始播放某帧。
    pub fn on_audio(&mut self, ts_ms: u32) {
        self.clock.update(ts_ms);
    }

    /// 决定某个视频帧应如何处理。
    ///
    /// `is_keyframe` 影响「严重错位」时的处理：
    /// 普通帧直接丢，关键帧则必须先解码（否则后续帧都会花屏）。
    pub fn decide(&mut self, video_ts_ms: u32, is_keyframe: bool) -> SyncAction {
        let Some(skew) = self.clock.skew(video_ts_ms) else {
            // 还没收到音频：先正常播，避免画面空白
            return SyncAction::Play;
        };

        if skew < -CATCHUP_HARD_MS {
            // 视频严重落后（超过 500ms）
            if is_keyframe {
                // 关键帧可立即重建同步，本身照常播放并计入统计
                self.played += 1;
                return SyncAction::Play;
            }
            // 普通帧：跳到下一个关键帧，同时计入「丢弃」与「跳转」
            self.seeks += 1;
            self.dropped += 1;
            return SyncAction::SeekKeyframe;
        }

        if skew < -TOLERANCE_MS {
            // 视频略落后：丢帧追赶
            self.dropped += 1;
            return SyncAction::Drop;
        }

        if skew > TOLERANCE_MS {
            // 视频超前：等一等
            self.waited += 1;
            return SyncAction::Wait;
        }

        self.played += 1;
        SyncAction::Play
    }

    /// 根据偏差给出建议的音频播放速率调整。
    ///
    /// 用于消除长期漂移（两端晶振频率不可能完全一致）。
    pub fn suggested_rate(&self, drift_ms: i64) -> f64 {
        if drift_ms.abs() < 20 {
            1.0
        } else if drift_ms > 0 {
            // 音频落后，稍微加快
            1.0 + (drift_ms as f64 / 2000.0).clamp(0.0, 0.05)
        } else {
            1.0 - ((-drift_ms) as f64 / 2000.0).clamp(0.0, 0.05)
        }
    }

    pub fn stats(&self) -> SyncStats {
        SyncStats {
            played: self.played,
            dropped: self.dropped,
            waited: self.waited,
            seeks: self.seeks,
        }
    }

    pub fn reset(&mut self) {
        self.clock.reset();
        self.played = 0;
        self.dropped = 0;
        self.waited = 0;
        self.seeks = 0;
    }
}

impl Default for AvSync {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SyncStats {
    pub played: u64,
    pub dropped: u64,
    pub waited: u64,
    pub seeks: u64,
}

/// 时间戳基准对齐。
///
/// 发送端与接收端的 `SystemTime` 不保证一致（尤其跨设备），
/// 因此不能直接用时间戳做端到端延迟计算。
///
/// 这里通过「首个包」建立偏移量，把发送端时间轴映射到本地时间轴。
#[derive(Debug)]
pub struct TimestampAligner {
    /// 发送端时间戳 - 本地时间戳
    offset_ms: i64,
    established: bool,
    /// 用于平滑偏移估计的窗口
    samples: VecDeque<i64>,
}

impl TimestampAligner {
    pub fn new() -> Self {
        Self {
            offset_ms: 0,
            established: false,
            samples: VecDeque::with_capacity(32),
        }
    }

    /// 用一对（发送端时间戳，本地时间）建立或更新偏移。
    ///
    /// 只取「最小的偏移」作为基准——因为网络延迟只会让偏移变大，
    /// 最小值最接近真实的时钟差。
    pub fn observe(&mut self, remote_ts_ms: u32, local_ms: i64) {
        let raw = remote_ts_ms as i64 - local_ms;

        if self.samples.len() == 32 {
            self.samples.pop_front();
        }
        self.samples.push_back(raw);

        // 取窗口最小值作为偏移估计
        if let Some(&min) = self.samples.iter().min() {
            self.offset_ms = min;
            self.established = true;
        }
    }

    /// 把发送端时间戳转成本地时间轴。
    pub fn to_local(&self, remote_ts_ms: u32) -> i64 {
        remote_ts_ms as i64 - self.offset_ms
    }

    pub fn is_established(&self) -> bool {
        self.established
    }

    pub fn offset(&self) -> i64 {
        self.offset_ms
    }

    pub fn reset(&mut self) {
        self.samples.clear();
        self.offset_ms = 0;
        self.established = false;
    }
}

impl Default for TimestampAligner {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_starts_unset() {
        let c = AudioClock::new();
        assert!(!c.is_started());
        assert!(c.now_ms().is_none());
        assert!(c.skew(1000).is_none());
    }

    #[test]
    fn clock_advances_with_real_time() {
        let mut c = AudioClock::new();
        c.update(1000);
        let now = c.now_ms().expect("应已启动");
        // 刚更新，应非常接近 1000
        assert!(
            (now as i64 - 1000).abs() < 50,
            "刚更新时音频时间应接近更新时间戳，实际 {now}"
        );
    }

    #[test]
    fn skew_positive_when_video_ahead() {
        let mut c = AudioClock::new();
        c.update(1000);
        // 视频时间戳比音频晚 200ms → 视频超前
        let skew = c.skew(1200).unwrap();
        assert!(skew > 100, "视频超前时应为正偏差，实际 {skew}");
    }

    #[test]
    fn skew_negative_when_video_late() {
        let mut c = AudioClock::new();
        c.update(1000);
        // 视频时间戳比音频早 200ms → 视频落后
        let skew = c.skew(800).unwrap();
        assert!(skew < -100, "视频落后时应为负偏差，实际 {skew}");
    }

    #[test]
    fn no_audio_means_play_immediately() {
        let mut s = AvSync::new();
        // 还没收到音频，应先播画面
        assert_eq!(s.decide(5000, true), SyncAction::Play);
        assert_eq!(s.decide(5033, false), SyncAction::Play);
    }

    #[test]
    fn synced_frame_plays() {
        let mut s = AvSync::new();
        s.on_audio(10_000);
        // 视频时间戳与音频时钟同步
        assert_eq!(s.decide(10_000, false), SyncAction::Play);
    }

    #[test]
    fn video_ahead_waits() {
        let mut s = AvSync::new();
        s.on_audio(10_000);
        let action = s.decide(10_500, false);
        assert_eq!(action, SyncAction::Wait, "视频超前应等待");
    }

    #[test]
    fn video_slightly_late_drops() {
        let mut s = AvSync::new();
        s.on_audio(10_000);
        // 视频落后 200ms（在容差外、硬阈值内）
        let action = s.decide(9_800, false);
        assert_eq!(action, SyncAction::Drop, "视频略落后应丢帧追赶");
    }

    #[test]
    fn video_way_late_seeks_keyframe() {
        let mut s = AvSync::new();
        s.on_audio(10_000);
        // 视频落后 800ms
        let action = s.decide(9_200, false);
        assert_eq!(action, SyncAction::SeekKeyframe, "严重落后应跳到关键帧");
    }

    #[test]
    fn keyframe_after_big_lag_plays() {
        let mut s = AvSync::new();
        s.on_audio(10_000);
        // 严重落后的关键帧：可以立即重新同步，直接播
        let action = s.decide(9_200, true);
        assert_eq!(action, SyncAction::Play, "关键帧落后时应直接播而非再跳");
    }

    #[test]
    fn stats_accumulate() {
        let mut s = AvSync::new();
        s.on_audio(10_000);
        s.decide(10_000, false); // play
        s.decide(10_500, false); // wait
        s.decide(9_800, false); // drop

        let st = s.stats();
        assert_eq!(st.played, 1);
        assert_eq!(st.waited, 1);
        assert_eq!(st.dropped, 1);
        assert_eq!(st.seeks, 0);
    }

    #[test]
    fn seek_counts_both_dropped_and_seek() {
        let mut s = AvSync::new();
        s.on_audio(10_000);
        // 严重落后的普通帧：既要丢弃也要记录跳转意图
        assert_eq!(s.decide(9_000, false), SyncAction::SeekKeyframe);
        let st = s.stats();
        assert_eq!(st.dropped, 1, "该帧被丢弃");
        assert_eq!(st.seeks, 1, "同时请求跳转");
        assert_eq!(st.played, 0);
    }

    #[test]
    fn rate_adjustment_bounded() {
        let mut c = AudioClock::new();
        c.adjust_rate(2.0);
        assert_eq!(c.rate(), 1.10, "速率上限 1.10");
        c.adjust_rate(0.1);
        assert_eq!(c.rate(), 0.90, "速率下限 0.90");
    }

    #[test]
    fn suggested_rate_near_one_when_synced() {
        let s = AvSync::new();
        assert_eq!(s.suggested_rate(0), 1.0);
        assert_eq!(s.suggested_rate(10), 1.0, "偏差小于 20ms 不调整");
    }

    #[test]
    fn suggested_rate_corrects_drift() {
        let s = AvSync::new();
        let r = s.suggested_rate(100);
        assert!(r > 1.0 && r <= 1.05, "音频落后应微加快，实际 {r}");

        let r = s.suggested_rate(-100);
        assert!(r < 1.0 && r >= 0.95, "音频超前应微减慢，实际 {r}");
    }

    #[test]
    fn aligner_establishes_offset() {
        let mut a = TimestampAligner::new();
        assert!(!a.is_established());

        // 发送端时间戳 10000，本地 5000 → 偏移 +5000
        a.observe(10_000, 5_000);
        assert!(a.is_established());
        assert_eq!(a.offset(), 5_000);

        // 转换回去应得到 5000
        assert_eq!(a.to_local(10_000), 5_000);
    }

    #[test]
    fn aligner_uses_minimum_offset() {
        let mut a = TimestampAligner::new();
        // 第一个样本网络延迟大
        a.observe(10_000, 4_000); // 偏移 6000
        // 后续样本更准确（延迟小）
        a.observe(10_033, 5_020); // 偏移 5013
        a.observe(10_066, 5_053); // 偏移 5013

        assert_eq!(a.offset(), 5_013, "应取最小偏移作为时钟差估计");
    }

    #[test]
    fn aligner_reset() {
        let mut a = TimestampAligner::new();
        a.observe(1000, 0);
        a.reset();
        assert!(!a.is_established());
        assert_eq!(a.offset(), 0);
    }

    #[test]
    fn sync_reset_clears_stats() {
        let mut s = AvSync::new();
        s.on_audio(1000);
        s.decide(1000, false);
        s.reset();
        assert_eq!(s.stats().played, 0);
        assert!(!s.clock().is_started());
    }
}
