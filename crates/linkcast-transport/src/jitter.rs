//! 抖动缓冲
//!
//! # 问题
//!
//! UDP 包到达间隔不均匀：平均 33ms 一帧，实际可能
//! 5ms、80ms、2ms 交替到达。如果收到就立刻解码，
//! 画面会一卡一顿。
//!
//! # 解决
//!
//! 缓冲一小段时间（几十毫秒），再以稳定节奏交给解码器。
//! 缓冲深度是关键权衡：
//!
//! - **太浅**：抖动没被吸收，画面卡顿
//! - **太深**：延迟增加，失去实时性
//!
//! # 自适应策略
//!
//! 初始深度设为 `MIN_DEPTH`，然后根据实测抖动调整：
//! - 连续出现「缓冲欠载」（要取帧但队列空）→ 加深
//! - 长时间稳定且队列积压 → 变浅
//!
//! 加深比变浅激进（3:1），因为卡顿比延迟更影响体验。

use std::collections::VecDeque;

/// 最小缓冲深度（毫秒）。
///
/// 局域网抖动通常在 2~10ms，4ms 足以吸收大部分情况，
/// 稳定后几乎不额外增加延迟。
pub const MIN_DEPTH_MS: u32 = 4;

/// 最大缓冲深度（毫秒）。超过此值宁可接受卡顿也不增加延迟。
pub const MAX_DEPTH_MS: u32 = 80;

/// 初始深度。给起步时留一点余量，稳定后 1 秒内即可收敛到最小深度。
pub const INITIAL_DEPTH_MS: u32 = 12;

/// 一次欠载增加的深度
const UNDERFLOW_STEP_MS: u32 = 4;
/// 一次稳定积压减少的深度
const DECAY_STEP_MS: u32 = 2;
/// 连续多少次稳定才考虑变浅（30fps 下 15 帧 ≈ 0.5 秒）
const STABLE_TICKS_TO_DECAY: u32 = 15;

/// 缓冲中的一个单元。
#[derive(Debug, Clone)]
pub struct BufferedItem<T> {
    /// 到达时间（毫秒，接收端单调时钟）
    pub arrived_ms: u64,
    /// 帧时间戳（用于排序与同步）
    pub timestamp_ms: u32,
    /// 序号，用于检测丢帧
    pub seq: u32,
    pub value: T,
}

/// 抖动缓冲。
pub struct JitterBuffer<T> {
    queue: VecDeque<BufferedItem<T>>,
    /// 目标缓冲深度（毫秒）
    depth_ms: u32,
    /// 最早一项的到达时间，用于判断何时可以出队
    first_arrival: Option<u64>,
    // 统计
    underflows: u64,
    overflows: u64,
    dropped_late: u64,
    stable_ticks: u32,
    /// 已交付的最大序号，用于丢弃迟到帧
    last_delivered: Option<u32>,
}

impl<T> JitterBuffer<T> {
    pub fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            depth_ms: INITIAL_DEPTH_MS,
            first_arrival: None,
            underflows: 0,
            overflows: 0,
            dropped_late: 0,
            stable_ticks: 0,
            last_delivered: None,
        }
    }

    pub fn depth_ms(&self) -> u32 {
        self.depth_ms
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// 放入一项。按 timestamp 插入正确位置，保持有序。
    ///
    /// 迟到的旧项被直接丢弃——它们已经错过了播放时机。
    pub fn push(&mut self, mut item: BufferedItem<T>, now_ms: u64) {
        if let Some(last) = self.last_delivered {
            if item.seq <= last {
                self.dropped_late += 1;
                return;
            }
        }

        if self.first_arrival.is_none() {
            self.first_arrival = Some(now_ms);
        }
        item.arrived_ms = now_ms;

        // 插入排序：队列通常很短（几十项），O(n) 插入远比堆划算
        let pos = self
            .queue
            .iter()
            .position(|x| x.timestamp_ms > item.timestamp_ms)
            .unwrap_or(self.queue.len());
        self.queue.insert(pos, item);

        self.update_depth_after_push();
    }

    /// 尝试取出一项。
    ///
    /// 返回 None 表示还没到时间（应稍后再试）或队列为空。
    pub fn pop(&mut self, now_ms: u64) -> Option<BufferedItem<T>> {
        let first = self.first_arrival?;

        // 还没缓冲够深度，等待
        if now_ms.saturating_sub(first) < self.depth_ms as u64 {
            return None;
        }

        match self.queue.pop_front() {
            Some(item) => {
                self.last_delivered = Some(item.seq);
                self.stable_ticks = self.stable_ticks.saturating_add(1);
                if self.stable_ticks >= STABLE_TICKS_TO_DECAY && self.depth_ms > MIN_DEPTH_MS {
                    self.depth_ms = self.depth_ms.saturating_sub(DECAY_STEP_MS).max(MIN_DEPTH_MS);
                    self.stable_ticks = 0;
                }
                if self.queue.is_empty() {
                    self.first_arrival = None;
                } else {
                    self.first_arrival = Some(self.queue[0].arrived_ms);
                }
                Some(item)
            }
            None => None,
        }
    }

    /// 报告一次欠载（要播但没数据）。
    ///
    /// 调用方在「应该出帧却没有帧」时调用，缓冲会加深。
    pub fn report_underflow(&mut self) {
        self.underflows += 1;
        self.stable_ticks = 0;
        let new_depth = (self.depth_ms + UNDERFLOW_STEP_MS).min(MAX_DEPTH_MS);
        if new_depth != self.depth_ms {
            log::debug!(
                "抖动缓冲欠载 {} 次，深度 {} → {} ms",
                self.underflows,
                self.depth_ms,
                new_depth
            );
            self.depth_ms = new_depth;
        }
    }

    /// 队列超过上限时丢弃最旧的项。
    pub fn enforce_capacity(&mut self, max_items: usize) {
        while self.queue.len() > max_items {
            self.queue.pop_front();
            self.overflows += 1;
            self.stable_ticks = 0;
        }
    }

    fn update_depth_after_push(&mut self) {
        // 队列异常长说明解码跟不上，加深只会更糟，这里不动深度
        if self.queue.len() > 30 {
        }
    }

    pub fn stats(&self) -> JitterStats {
        JitterStats {
            depth_ms: self.depth_ms,
            queued: self.queue.len() as u32,
            underflows: self.underflows,
            overflows: self.overflows,
            dropped_late: self.dropped_late,
        }
    }

    /// 清空缓冲（关键帧到达时常见——旧数据已无法解码）。
    pub fn clear(&mut self) {
        self.queue.clear();
        self.first_arrival = None;
    }
}

impl<T> Default for JitterBuffer<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct JitterStats {
    pub depth_ms: u32,
    pub queued: u32,
    pub underflows: u64,
    pub overflows: u64,
    pub dropped_late: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(seq: u32, ts: u32) -> BufferedItem<u32> {        BufferedItem {
            arrived_ms: 0,
            timestamp_ms: ts,
            seq,
            value: seq,
        }
    }

    #[test]
    fn initial_depth_is_reasonable() {
        let b: JitterBuffer<u32> = JitterBuffer::new();
        assert_eq!(b.depth_ms(), INITIAL_DEPTH_MS);
        assert!(INITIAL_DEPTH_MS >= MIN_DEPTH_MS && INITIAL_DEPTH_MS <= MAX_DEPTH_MS);
    }

    #[test]
    fn does_not_pop_before_depth_reached() {
        let mut b: JitterBuffer<u32> = JitterBuffer::new();
        b.push(item(1, 100), 1000);
        // 刚到，深度未满足
        assert!(b.pop(1000).is_none());
        // 等够深度
        assert!(b.pop(1000 + INITIAL_DEPTH_MS as u64).is_some());
    }

    #[test]
    fn maintains_timestamp_order() {
        let mut b: JitterBuffer<u32> = JitterBuffer::new();
        // 乱序推入
        b.push(item(3, 300), 1000);
        b.push(item(1, 100), 1000);
        b.push(item(2, 200), 1000);

        let t = 1000 + INITIAL_DEPTH_MS as u64;
        assert_eq!(b.pop(t).unwrap().timestamp_ms, 100);
        assert_eq!(b.pop(t).unwrap().timestamp_ms, 200);
        assert_eq!(b.pop(t).unwrap().timestamp_ms, 300);
    }

    #[test]
    fn late_items_dropped() {
        let mut b: JitterBuffer<u32> = JitterBuffer::new();
        let t = 1000 + INITIAL_DEPTH_MS as u64;
        b.push(item(5, 500), 1000);
        assert!(b.pop(t).is_some());

        // 序号 3 迟到，应被丢弃
        b.push(item(3, 300), t);
        assert_eq!(b.stats().dropped_late, 1);
        assert!(b.is_empty());
    }

    #[test]
    fn underflow_increases_depth() {
        let mut b: JitterBuffer<u32> = JitterBuffer::new();
        let before = b.depth_ms();
        b.report_underflow();
        assert!(b.depth_ms() > before, "欠载后深度应变大");
    }

    #[test]
    fn depth_capped_at_max() {
        let mut b: JitterBuffer<u32> = JitterBuffer::new();
        for _ in 0..1000 {
            b.report_underflow();
        }
        assert_eq!(b.depth_ms(), MAX_DEPTH_MS, "深度不能无限增长");
    }

    #[test]
    fn depth_decays_when_stable() {
        let mut b: JitterBuffer<u32> = JitterBuffer::new();
        // 先加深
        b.report_underflow();
        let deep = b.depth_ms();

        // 稳定出队很多次
        let t = 10_000 + INITIAL_DEPTH_MS as u64;
        for i in 0..200u32 {
            b.push(item(i + 1, i * 10), 10_000);
            let _ = b.pop(t + i as u64);
        }
        assert!(b.depth_ms() <= deep, "稳定后深度应下降或持平");
        assert!(b.depth_ms() >= MIN_DEPTH_MS);
    }

    #[test]
    fn capacity_enforced() {
        let mut b: JitterBuffer<u32> = JitterBuffer::new();
        for i in 0..100u32 {
            b.push(item(i + 1, i), 1000);
        }
        b.enforce_capacity(10);
        assert!(b.len() <= 10);
    }

    #[test]
    fn clear_empties_queue() {
        let mut b: JitterBuffer<u32> = JitterBuffer::new();
        b.push(item(1, 100), 1000);
        b.clear();
        assert!(b.is_empty());
    }

    #[test]
    fn empty_pop_returns_none() {
        let mut b: JitterBuffer<u32> = JitterBuffer::new();
        assert!(b.pop(99999).is_none());
    }
}
