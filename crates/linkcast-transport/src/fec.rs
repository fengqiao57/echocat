//! 前向纠错（FEC）
//!
//! # 为什么需要
//!
//! H.264 帧内不能有空洞——丢一个分片，整帧就废了。
//! 局域网 Wi-Fi 的丢包率通常在 0.1%~2%，看似不高，但
//! 一个 340 片的 1080p 关键帧，丢包率 1% 时整帧存活率只有 (0.99)^340 ≈ 3%。
//!
//! 重传能解决，但至少需要 1.5 RTT（约 10~30ms），对实时画面太慢。
//!
//! # 方案：XOR 冗余
//!
//! 把 N 个分片异或成一个冗余片。收到任意 N 个（原始 + 冗余）即可恢复。
//!
//! 对 1 片丢失的理想场景，只需 1 个冗余片就能恢复整帧。
//!
//! # 为什么不用 Reed-Solomon
//!
//! RS 更强（能恢复任意 k 片丢失），但需要 GF(256) 矩阵运算，
//! 代码量和 CPU 开销都显著更高。本项目的丢包模型是「零星丢失」，
//! 分组 XOR 已经足够，且能在 3ms 内处理完一个 4K 帧。
//!
//! 实现上采用**分组 XOR**：每 `group_size` 片生成 1 个冗余片。
//! 这样丢失集中在某一组内时仍能恢复，比全局单冗余强得多。

use std::collections::BTreeMap;

/// FEC 分组大小：每 8 片生成 1 个冗余片。
///
/// 权衡：
/// - 太大：一组丢了 2 片就无法恢复
/// - 太小：冗余开销高（1/4 时增 25% 带宽）
///
/// 1/8 即 +12.5% 带宽，可容忍「每组最多丢 1 片」。
pub const DEFAULT_GROUP_SIZE: usize = 8;

/// 一个 FEC 组的描述。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FecGroup {
    /// 该组覆盖的分片范围 [start, end)
    pub start: u16,
    pub end: u16,
    /// 冗余片数据长度
    pub data_len: u16,
}

/// 生成 FEC 冗余片。
///
/// 返回 Vec<(分片索引, 冗余数据)>，分片索引用 `fragment_count` 之后的编号。
pub fn encode_groups(fragments: &[Vec<u8>], group_size: usize) -> Vec<(u16, Vec<u8>)> {
    if fragments.len() <= 1 || group_size == 0 {
        return Vec::new();
    }

    let max_len = fragments.iter().map(|f| f.len()).max().unwrap_or(0);
    let mut out = Vec::new();

    for (gi, chunk) in fragments.chunks(group_size).enumerate() {
        // 单片的组不需要冗余（丢了就直接算丢，冗余也没用）
        if chunk.len() < 2 {
            continue;
        }

        // 所有片按最长长度补齐后异或。
        // 补齐用 0，接收端恢复时按原长度截断——因为原始分片的长度
        // 由包头 data_len 给出，所以补零不影响正确性。
        let mut acc = vec![0u8; max_len];
        for frag in chunk {
            for (i, b) in frag.iter().enumerate() {
                acc[i] ^= b;
            }
        }

        // 冗余片编号 = 总片数 + 组号，保证不与原始分片冲突
        let index = (fragments.len() + gi) as u16;
        out.push((index, acc));
    }

    out
}

/// 尝试恢复缺失的分片。
///
/// 输入：已收到的分片（index → data）、缺失的索引列表、冗余片列表。
/// 输出：恢复出的 (index, data)。
///
/// 只在「某组恰好缺 1 片且其冗余片已收到」时才能恢复。
pub fn try_recover(
    received: &BTreeMap<u16, Vec<u8>>,
    missing: &[u16],
    redundant: &BTreeMap<u16, Vec<u8>>,
    total_fragments: u16,
    group_size: usize,
) -> Vec<(u16, Vec<u8>)> {
    let mut recovered = Vec::new();
    if missing.is_empty() || group_size == 0 {
        return recovered;
    }

    let max_len = received.values().map(|d| d.len()).max().unwrap_or(0);
    let red_max = redundant.values().map(|d| d.len()).max().unwrap_or(0);
    let max_len = max_len.max(red_max);

    // 分组检查
    let total_groups = total_fragments.div_ceil(group_size as u16);
    for g in 0..total_groups {
        let start = (g as usize * group_size) as u16;
        let end = ((g as usize + 1) * group_size).min(total_fragments as usize) as u16;

        let missing_in_group: Vec<u16> = missing
            .iter()
            .copied()
            .filter(|&i| i >= start && i < end)
            .collect();

        // 只有恰好缺 1 片才可恢复
        if missing_in_group.len() != 1 {
            continue;
        }

        // 找该组的冗余片
        let red_index = total_fragments + g;
        let Some(red) = redundant.get(&red_index) else {
            continue;
        };

        let target = missing_in_group[0];

        // 重建：冗余 XOR 所有已收到的组内成员
        let mut buf = vec![0u8; max_len];
        buf[..red.len().min(max_len)].copy_from_slice(&red[..red.len().min(max_len)]);

        for i in start..end {
            if i == target {
                continue;
            }
            if let Some(data) = received.get(&i) {
                for (j, b) in data.iter().enumerate() {
                    if j < max_len {
                        buf[j] ^= b;
                    }
                }
            }
        }

        recovered.push((target, buf));
    }

    recovered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xor_recovers_single_missing_in_group() {
        // 8 片一组，丢第 3 片
        let frags: Vec<Vec<u8>> = (0..8u8).map(|i| vec![i; 100]).collect();
        let red = encode_groups(&frags, 8);
        assert_eq!(red.len(), 1, "8 片应产生 1 个冗余片");

        let mut received = BTreeMap::new();
        for (i, f) in frags.iter().enumerate() {
            if i != 3 {
                received.insert(i as u16, f.clone());
            }
        }
        let mut redundant = BTreeMap::new();
        redundant.insert(red[0].0, red[0].1.clone());

        let rec = try_recover(&received, &[3], &redundant, 8, 8);
        assert_eq!(rec.len(), 1);
        assert_eq!(rec[0].0, 3);
        assert_eq!(&rec[0].1[..100], &frags[3][..], "恢复的数据必须与原数据一致");
    }

    #[test]
    fn cannot_recover_two_missing_in_same_group() {
        let frags: Vec<Vec<u8>> = (0..8u8).map(|i| vec![i; 50]).collect();
        let red = encode_groups(&frags, 8);

        let mut received = BTreeMap::new();
        for (i, f) in frags.iter().enumerate() {
            if i != 2 && i != 5 {
                received.insert(i as u16, f.clone());
            }
        }
        let mut redundant = BTreeMap::new();
        redundant.insert(red[0].0, red[0].1.clone());

        let rec = try_recover(&received, &[2, 5], &redundant, 8, 8);
        assert!(rec.is_empty(), "同组丢 2 片无法用单冗余恢复");
    }

    #[test]
    fn different_groups_recover_independently() {
        // 16 片 = 2 组，每组各丢 1 片
        let frags: Vec<Vec<u8>> = (0..16u8).map(|i| vec![i; 30]).collect();
        let red = encode_groups(&frags, 8);
        assert_eq!(red.len(), 2);

        let mut received = BTreeMap::new();
        for (i, f) in frags.iter().enumerate() {
            if i != 1 && i != 10 {
                received.insert(i as u16, f.clone());
            }
        }
        let mut redundant = BTreeMap::new();
        for (i, d) in &red {
            redundant.insert(*i, d.clone());
        }

        let rec = try_recover(&received, &[1, 10], &redundant, 16, 8);
        assert_eq!(rec.len(), 2, "不同组各丢 1 片应都能恢复");
    }

    #[test]
    fn unequal_lengths_handled() {
        // 长度不同的分片（最后一组常见）
        let frags = vec![
            vec![1u8; 100],
            vec![2u8; 50],
            vec![3u8; 80],
        ];
        let red = encode_groups(&frags, 8);
        assert_eq!(red.len(), 1);

        let mut received = BTreeMap::new();
        received.insert(0u16, frags[0].clone());
        received.insert(2u16, frags[2].clone());
        let mut redundant = BTreeMap::new();
        redundant.insert(red[0].0, red[0].1.clone());

        let rec = try_recover(&received, &[1], &redundant, 3, 8);
        assert_eq!(rec.len(), 1);
        // 恢复的数据长度可能与原片不同（补齐到最长），但前 50 字节必须正确
        assert_eq!(&rec[0].1[..50], &frags[1][..]);
    }

    #[test]
    fn no_redundancy_for_tiny_frames() {
        assert!(encode_groups(&[vec![1u8; 10]], 8).is_empty());
        assert!(encode_groups(&[], 8).is_empty());
    }

    #[test]
    fn zero_group_size_safe() {
        assert!(encode_groups(&[vec![1u8; 10], vec![2u8; 10]], 0).is_empty());
        assert!(try_recover(&BTreeMap::new(), &[0], &BTreeMap::new(), 2, 0).is_empty());
    }
}
