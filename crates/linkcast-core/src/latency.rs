//! 延迟与自适应
//!
//! 「低延迟」不是某一处的优化，而是一条预算线。本模块负责：
//! - 收集各环节耗时，判断瓶颈在哪
//! - 根据网络与温度状况自动升降档
//!
//! 目标延迟（5GHz Wi-Fi，1080p30）：**40ms 端到端**。
//!
//! 预算分配：
//!   采集 + 硬编      8ms
//!   Wi-Fi 传输       12ms
//!   解码 + 输出      8ms
//!   显示/驱动缓冲    8ms
//!   余量             4ms
//!   ----------------------
//!   合计             40ms

use std::collections::VecDeque;

use crate::protocol::VideoProfile;

/// 各环节延迟预算（毫秒）。
pub mod budget {
    pub const CAPTURE_ENCODE: u32 = 8;
    pub const WIFI_TRANSIT: u32 = 12;
    pub const DECODE_OUTPUT: u32 = 8;
    pub const DISPLAY_BUFFER: u32 = 8;
    pub const HEADROOM: u32 = 4;

    pub const TARGET_TOTAL: u32 =
        CAPTURE_ENCODE + WIFI_TRANSIT + DECODE_OUTPUT + DISPLAY_BUFFER + HEADROOM;
}

/// 单帧耗时采样。
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameTiming {
    /// 采集 → 编码完成（毫秒）
    pub encode_ms: f32,
    /// 发送 → 接收（毫秒），含网络与抖动缓冲
    pub network_ms: f32,
    /// 解码 → 输出到驱动（毫秒）
    pub decode_ms: f32,
}

impl FrameTiming {
    pub fn total(&self) -> f32 {
        self.encode_ms + self.network_ms + self.decode_ms
    }
}

/// 滑动窗口统计。样本数固定，避免内存增长。
#[derive(Debug)]
pub struct RollingStats {
    window: VecDeque<f32>,
    capacity: usize,
}

impl RollingStats {
    pub fn new(capacity: usize) -> Self {
        Self {
            window: VecDeque::with_capacity(capacity),
            capacity: capacity.max(1),
        }
    }

    pub fn push(&mut self, v: f32) {
        if self.window.len() == self.capacity {
            self.window.pop_front();
        }
        self.window.push_back(v);
    }

    pub fn mean(&self) -> f32 {
        if self.window.is_empty() {
            return 0.0;
        }
        self.window.iter().sum::<f32>() / self.window.len() as f32
    }

    /// 第 p 百分位（0.0~1.0）。P95 用来识别「偶发卡顿」。
    pub fn percentile(&self, p: f32) -> f32 {
        if self.window.is_empty() {
            return 0.0;
        }
        let mut sorted: Vec<f32> = self.window.iter().copied().collect();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let idx = ((sorted.len() - 1) as f32 * p.clamp(0.0, 1.0)).round() as usize;
        sorted[idx]
    }

    pub fn is_empty(&self) -> bool {
        self.window.is_empty()
    }

    pub fn len(&self) -> usize {
        self.window.len()
    }
}

/// 手机温度等级（0 正常，1 偏热，2 过热，3 极限）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ThermalLevel {
    Normal = 0,
    Warm = 1,
    Hot = 2,
    Critical = 3,
}

impl ThermalLevel {
    pub fn from_raw(level: u8) -> Self {
        match level {
            0 => Self::Normal,
            1 => Self::Warm,
            2 => Self::Hot,
            _ => Self::Critical,
        }
    }
}

/// 自适应控制器。
///
/// 输入：当前延迟、丢包、温度。
/// 输出：应该使用的视频档位。
pub struct AdaptiveController {
    /// 正常档位
    normal: VideoProfile,
    /// 流畅档位（动作场景）
    smooth: VideoProfile,
    /// 保底档位（过热）
    floor: VideoProfile,
    latency: RollingStats,
    /// 连续多少次样本超出预算才降档（防抖动）
    slow_streak: u32,
    /// 连续多少次样本良好才升档
    good_streak: u32,
    current_tier: Tier,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Smooth,
    Normal,
    Floor,
}

/// 降档阈值：超过预算 1.5 倍即视为慢。
const SLOW_FACTOR: f32 = 1.5;
/// 降档需连续 N 个慢样本
const SLOW_STREAK_TO_DOWNGRADE: u32 = 10;
/// 升档需连续 N 个快样本
const GOOD_STREAK_TO_UPGRADE: u32 = 150;
/// 升档门槛：低于预算的 0.9 倍
const GOOD_FACTOR: f32 = 0.9;

impl AdaptiveController {
    pub fn new() -> Self {
        Self {
            normal: VideoProfile::default(),
            smooth: VideoProfile::smooth(),
            floor: VideoProfile::thermal_floor(),
            latency: RollingStats::new(120),
            slow_streak: 0,
            good_streak: 0,
            current_tier: Tier::Normal,
        }
    }

    /// 喂入一帧的端到端延迟。
    pub fn sample(&mut self, latency_ms: f32, thermal: ThermalLevel) -> Tier {
        self.latency.push(latency_ms);

        // 温度是硬约束：过热立即降到底，不看延迟
        if thermal >= ThermalLevel::Hot {
            self.current_tier = Tier::Floor;
            self.slow_streak = 0;
            self.good_streak = 0;
            return self.current_tier;
        }

        // 温度偏热时不允许升到 Smooth（更耗电的档）
        let allow_smooth = thermal == ThermalLevel::Normal;

        let target = budget::TARGET_TOTAL as f32;

        if latency_ms > target * SLOW_FACTOR {
            self.slow_streak += 1;
            self.good_streak = 0;
        } else if latency_ms < target * GOOD_FACTOR {
            self.good_streak += 1;
            self.slow_streak = 0;
        } else {
            // 中间区间：两个计数都缓慢衰减，避免记忆过久
            self.slow_streak = self.slow_streak.saturating_sub(1);
            self.good_streak = self.good_streak.saturating_sub(1);
        }

        if self.slow_streak >= SLOW_STREAK_TO_DOWNGRADE {
            self.current_tier = match self.current_tier {
                Tier::Smooth => Tier::Normal,
                Tier::Normal => Tier::Floor,
                Tier::Floor => Tier::Floor,
            };
            self.slow_streak = 0;
        } else if self.good_streak >= GOOD_STREAK_TO_UPGRADE {
            self.current_tier = match self.current_tier {
                Tier::Floor => Tier::Normal,
                Tier::Normal if allow_smooth => Tier::Smooth,
                Tier::Normal => Tier::Normal,
                Tier::Smooth => Tier::Smooth,
            };
            self.good_streak = 0;
        }

        self.current_tier
    }

    pub fn profile(&self) -> VideoProfile {
        match self.current_tier {
            Tier::Smooth => self.smooth.clone(),
            Tier::Normal => self.normal.clone(),
            Tier::Floor => self.floor.clone(),
        }
    }

    pub fn current_tier(&self) -> Tier {
        self.current_tier
    }

    /// 平均延迟（毫秒）
    pub fn mean_latency(&self) -> f32 {
        self.latency.mean()
    }

    /// P95 延迟（毫秒），用于 UI 展示「最差帧」
    pub fn p95_latency(&self) -> f32 {
        self.latency.percentile(0.95)
    }
}

impl Default for AdaptiveController {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_adds_up() {
        assert_eq!(budget::TARGET_TOTAL, 40);
    }

    #[test]
    fn rolling_stats_mean_and_percentile() {
        let mut s = RollingStats::new(10);
        for v in 1..=10 {
            s.push(v as f32);
        }
        assert!((s.mean() - 5.5).abs() < 1e-6);
        assert!((s.percentile(1.0) - 10.0).abs() < 1e-6);
        assert!((s.percentile(0.0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn rolling_window_caps_length() {
        let mut s = RollingStats::new(3);
        for v in 1..=100 {
            s.push(v as f32);
        }
        assert_eq!(s.len(), 3);
        assert!((s.mean() - 99.0).abs() < 1e-6);
    }

    #[test]
    fn slows_down_after_sustained_latency() {
        let mut c = AdaptiveController::new();
        assert_eq!(c.current_tier(), Tier::Normal);
        for _ in 0..SLOW_STREAK_TO_DOWNGRADE {
            c.sample(100.0, ThermalLevel::Normal);
        }
        assert_eq!(c.current_tier(), Tier::Floor);
    }

    #[test]
    fn single_spike_does_not_downgrade() {
        let mut c = AdaptiveController::new();
        c.sample(200.0, ThermalLevel::Normal);
        assert_eq!(c.current_tier(), Tier::Normal);
    }

    #[test]
    fn thermal_critical_forces_floor() {
        let mut c = AdaptiveController::new();
        c.sample(10.0, ThermalLevel::Critical);
        assert_eq!(c.current_tier(), Tier::Floor);
        assert_eq!(c.profile().width, 640);
    }

    #[test]
    fn recovers_when_latency_good() {
        let mut c = AdaptiveController::new();
        // 先降到底
        for _ in 0..SLOW_STREAK_TO_DOWNGRADE {
            c.sample(120.0, ThermalLevel::Normal);
        }
        assert_eq!(c.current_tier(), Tier::Floor);
        // 稳定良好后升回 Normal
        for _ in 0..GOOD_STREAK_TO_UPGRADE {
            c.sample(10.0, ThermalLevel::Normal);
        }
        assert!(matches!(c.current_tier(), Tier::Normal | Tier::Smooth));
    }

    #[test]
    fn frame_timing_total() {
        let t = FrameTiming {
            encode_ms: 5.0,
            network_ms: 12.0,
            decode_ms: 6.0,
        };
        assert!((t.total() - 23.0).abs() < 1e-6);
    }
}
