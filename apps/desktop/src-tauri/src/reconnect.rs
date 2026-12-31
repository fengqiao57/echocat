//! 重连策略
//!
//! # 为什么需要
//!
//! 局域网连接中断是常态：
//! - 手机锁屏被系统挂起
//! - Wi-Fi 切换频段
//! - 路由器短暂抖动
//! - 手机切到后台被限流
//!
//! 如果每次都要用户手动点"重新连接"，体验极差。
//!
//! # 策略：指数退避
//!
//! 立即重试 → 1s → 2s → 4s → 8s → 封顶 15s
//!
//! **为什么指数退避**：网络恢复通常需要几秒。
//! 固定 1 秒会一直失败（还浪费电），退避太慢又会让用户觉得"卡住了"。
//!
//! **为什么要封顶**：用户可能长时间离开又回来，
//! 封顶保证恢复时能较快重连。

use std::time::Duration;

/// 首次重试延迟
const BASE_DELAY_MS: u64 = 1_000;
/// 最大重试延迟
const MAX_DELAY_MS: u64 = 15_000;
/// 退避倍数
const BACKOFF_FACTOR: u64 = 2;
/// 连续失败多少次后放弃（0 表示永不放弃）
pub const DEFAULT_MAX_ATTEMPTS: u32 = 0;

/// 重连控制器。
#[derive(Debug, Clone)]
pub struct ReconnectPolicy {
    attempt: u32,
    max_attempts: u32,
}

impl ReconnectPolicy {
    pub fn new() -> Self {
        Self {
            attempt: 0,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
        }
    }

    /// 限制最大尝试次数。0 表示无限重试。
    pub fn with_max_attempts(mut self, n: u32) -> Self {
        self.max_attempts = n;
        self
    }

    /// 下一次应等待多久。返回 None 表示已放弃。
    pub fn next_delay(&mut self) -> Option<Duration> {
        self.attempt += 1;

        if self.max_attempts > 0 && self.attempt > self.max_attempts {
            return None;
        }

        // 1s, 2s, 4s, 8s, 15s, 15s, ...
        let exp = BACKOFF_FACTOR.saturating_pow(self.attempt.saturating_sub(1).min(10));
        let delay = BASE_DELAY_MS.saturating_mul(exp).min(MAX_DELAY_MS);

        Some(Duration::from_millis(delay))
    }

    /// 连接成功后重置。
    pub fn reset(&mut self) {
        self.attempt = 0;
    }

    pub fn attempts(&self) -> u32 {
        self.attempt
    }

    /// 当前重试进行到第几次（给 UI 显示「第 3 次重试…」）。
    pub fn describe_zh(&self) -> String {
        if self.attempt == 0 {
            "未重试".into()
        } else {
            format!("第 {} 次重试", self.attempt)
        }
    }
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self::new()
    }
}

/// 判断错误是否值得重试。
///
/// 有些错误重试也没用，立即重试只会浪费用户时间：
/// - 配对码错误 → 需要用户重新扫码
/// - 协议版本不兼容 → 需要更新应用
pub fn is_retryable(reason: &str) -> bool {
    let r = reason.to_lowercase();

    // 明确不可重试的情况
    if r.contains("配对码") || r.contains("pairing") {
        return false;
    }
    if r.contains("版本不兼容") || r.contains("version") {
        return false;
    }
    if r.contains("拒绝配对") {
        return false;
    }

    // 其余（超时、断线、拒绝连接）都可重试
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_follow_exponential_backoff() {
        let mut p = ReconnectPolicy::new();
        assert_eq!(p.next_delay(), Some(Duration::from_millis(1_000)));
        assert_eq!(p.next_delay(), Some(Duration::from_millis(2_000)));
        assert_eq!(p.next_delay(), Some(Duration::from_millis(4_000)));
        assert_eq!(p.next_delay(), Some(Duration::from_millis(8_000)));
        assert_eq!(p.next_delay(), Some(Duration::from_millis(15_000)));
    }

    #[test]
    fn delay_is_capped() {
        let mut p = ReconnectPolicy::new();
        for _ in 0..20 {
            let d = p.next_delay().unwrap();
            assert!(d <= Duration::from_millis(MAX_DELAY_MS), "延迟不得超过上限");
        }
    }

    #[test]
    fn reset_clears_attempts() {
        let mut p = ReconnectPolicy::new();
        p.next_delay();
        p.next_delay();
        assert_eq!(p.attempts(), 2);
        p.reset();
        assert_eq!(p.attempts(), 0);
        assert_eq!(p.next_delay(), Some(Duration::from_millis(1_000)));
    }

    #[test]
    fn max_attempts_respected() {
        let mut p = ReconnectPolicy::new().with_max_attempts(3);
        assert!(p.next_delay().is_some());
        assert!(p.next_delay().is_some());
        assert!(p.next_delay().is_some());
        assert!(p.next_delay().is_none(), "超过上限应放弃");
    }

    #[test]
    fn pairing_error_not_retryable() {
        assert!(!is_retryable("配对码错误，请重新扫描二维码"));
        assert!(!is_retryable("对方拒绝配对"));
    }

    #[test]
    fn version_error_not_retryable() {
        assert!(!is_retryable("协议版本不兼容：本机 1，对方 2"));
    }

    #[test]
    fn network_errors_are_retryable() {
        assert!(is_retryable("握手超时，手机端未响应"));
        assert!(is_retryable("连接被拒绝"));
        assert!(is_retryable("手机端连接中断"));
        assert!(is_retryable("长时间未收到统计数据"));
    }

    #[test]
    fn describe_zh() {
        let mut p = ReconnectPolicy::new();
        assert_eq!(p.describe_zh(), "未重试");
        p.next_delay();
        assert!(p.describe_zh().contains("第 1 次"));
    }
}
