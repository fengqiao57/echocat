//! OpenH264 解码器（主方案）
//!
//! # 为什么用 OpenH264 而不是 Media Foundation
//!
//! Media Foundation 在某些 Windows 环境（精简版系统、缺少 Media Feature Pack、
//! 某些虚拟化环境）上会因为 Stream Change 死循环而完全无法解码。
//! 实测在 Windows 10 企业版 19044 上就复现了该问题。
//!
//! OpenH264 是 Cisco 的参考实现，BSD-2-Clause 协议（与 MIT 兼容），
//! 编译进二进制后**不依赖任何系统组件**，行为在所有 Windows 上一致。
//!
//! 代价：纯软件解码，CPU 占用高于硬件解码。
//! 对 1080p30 在单核上约 8-15% CPU，可接受。
//!
//! # 分层策略
//!
//! - **优先**：OpenH264（稳定、跨环境一致）
//! - 系统有硬件解码需求时：可由调用方接入 MF（见 `mf_decoder`）
//!
//! 这样保证「在所有机器上都能用」是底线，「在有条件的机器上更快」是加分项。

use anyhow::{Context, Result};
use openh264::decoder::{Decoder, DecoderConfig};
use openh264::formats::YUVSource;

use crate::h264::{split_annexb, NalType, ParameterSets};

/// 解出的一帧（YUV420 平面）。
pub struct DecodedYuvFrame {
    /// Y 平面（width × height）
    pub y: Vec<u8>,
    /// U 平面（(width/2) × (height/2)）
    pub u: Vec<u8>,
    /// V 平面（(width/2) × (height/2)）
    pub v: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl DecodedYuvFrame {
    /// 转成 NV12（OBS 虚拟摄像头要求的格式）。
    ///
    /// YUV420P 是三个独立平面；NV12 是 Y 平面 + 交错 UV 平面。
    /// 转换时 U/V 要交错写入：`[U0, V0, U1, V1, ...]`。
    pub fn to_nv12(&self) -> Vec<u8> {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut out = Vec::with_capacity(w * h * 3 / 2);

        // Y 平面直接拷贝
        out.extend_from_slice(&self.y);

        // UV 交错
        let uv_len = (w / 2) * (h / 2);
        for i in 0..uv_len {
            let u = self.u.get(i).copied().unwrap_or(128);
            let v = self.v.get(i).copied().unwrap_or(128);
            out.push(u);
            out.push(v);
        }

        // 确保长度精确（部分解码器给的平面可能略有出入）
        out.resize(w * h * 3 / 2, 128);
        out
    }
}

/// OpenH264 解码器封装。
pub struct OpenH264Decoder {
    decoder: Decoder,
    dimension_hint: (usize, usize),
    /// 缓存的参数集，用于关键帧重注入
    param_sets: ParameterSets,
    /// 统计
    frames_decoded: u64,
    frames_failed: u64,
}

impl OpenH264Decoder {
    /// 新建解码器。
    pub fn new(width: u32, height: u32) -> Result<Self> {
        let config = DecoderConfig::new();
        let decoder = Decoder::with_api_config(openh264::OpenH264API::from_source(), config)
            .context("初始化 OpenH264 解码器失败")?;

        Ok(Self {
            decoder,
            dimension_hint: (width as usize, height as usize),
            param_sets: ParameterSets::default(),
            frames_decoded: 0,
            frames_failed: 0,
        })
    }

    /// 喂入 Annex-B 数据，返回解出的帧（可能 0 或 N 帧）。
    ///
    /// 正确用法：把接收到的每一"帧"数据（含 SPS/PPS 的关键帧）依次传入。
    /// 解码器内部维护状态，不需要手动排序。
    pub fn decode(&mut self, annex_b: &[u8]) -> Vec<DecodedYuvFrame> {
        let mut out = Vec::new();

        // 更新参数集缓存（关键帧会用得到）
        self.param_sets.update(annex_b);

        // OpenH264 的 decode 一次处理一个访问单元。
        // 若输入含多个 NAL，直接整块喂入即可——它内部会解析。
        match self.decoder.decode(annex_b) {
            Ok(Some(yuv)) => {
                let (w, h) = yuv.dimensions();
                let (ys, us, vs) = yuv.strides();

                // 从 OpenH264 的平面直接读取，按 stride 抽取有效像素。
                // 不能直接 memcpy：平面可能带行填充（stride > width）。
                let mut y = vec![0u8; w * h];
                let ysrc = yuv.y();
                for row in 0..h {
                    let src = row * ys;
                    let dst = row * w;
                    if src + w <= ysrc.len() {
                        y[dst..dst + w].copy_from_slice(&ysrc[src..src + w]);
                    }
                }

                let cw = w / 2;
                let ch = h / 2;
                let mut u = vec![128u8; cw * ch];
                let mut v = vec![128u8; cw * ch];

                let usrc = yuv.u();
                let vsrc = yuv.v();
                for row in 0..ch {
                    let src = row * us;
                    let dst = row * cw;
                    if src + cw <= usrc.len() {
                        u[dst..dst + cw].copy_from_slice(&usrc[src..src + cw]);
                    }
                    let src_v = row * vs;
                    if src_v + cw <= vsrc.len() {
                        v[dst..dst + cw].copy_from_slice(&vsrc[src_v..src_v + cw]);
                    }
                }

                self.frames_decoded += 1;
                self.dimension_hint = (w, h);

                out.push(DecodedYuvFrame {
                    y,
                    u,
                    v,
                    width: w as u32,
                    height: h as u32,
                });
            }
            Ok(None) => {
                // 正常：数据攒得还不够（如只有 SPS/PPS）
            }
            Err(e) => {
                self.frames_failed += 1;
                log::trace!("解码失败: {e}");
            }
        }

        out
    }

    /// 解码一个完整帧，但自动补齐参数集。
    ///
    /// 网络传输中如果关键帧丢了 SPS/PPS，解码器会黑屏。
    /// 这里在关键帧缺少参数集时自动注入。
    pub fn decode_with_parameter_sets(&mut self, frame: &[u8], is_keyframe: bool) -> Vec<DecodedYuvFrame> {
        if !is_keyframe || !self.param_sets.is_complete() {
            return self.decode(frame);
        }

        // 检查该关键帧是否已自带参数集
        let has_ps = split_annexb(frame)
            .iter()
            .any(|n| matches!(n.nal_type, NalType::Sps | NalType::Pps));

        if has_ps {
            self.decode(frame)
        } else {
            let with_ps = self.param_sets.prefix_frame(frame);
            self.decode(&with_ps)
        }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.dimension_hint.0 as u32, self.dimension_hint.1 as u32)
    }

    pub fn stats(&self) -> (u64, u64) {
        (self.frames_decoded, self.frames_failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_decoder() {
        let d = OpenH264Decoder::new(1280, 720);
        assert!(d.is_ok(), "OpenH264 解码器应能创建");
    }

    #[test]
    fn empty_input_returns_nothing() {
        let mut d = OpenH264Decoder::new(640, 480).unwrap();
        assert!(d.decode(&[]).is_empty());
    }

    #[test]
    fn garbage_does_not_panic() {
        let mut d = OpenH264Decoder::new(640, 480).unwrap();
        for _ in 0..10 {
            let _ = d.decode(&[0xFF; 200]);
        }
        // 应记录失败但不崩溃
        let (_, failed) = d.stats();
        assert!(failed > 0, "垃圾数据应被记为解码失败");
    }

    #[test]
    fn yuv420_to_nv12_layout() {
        // 4x4 的 YUV420：Y=16 字节，U/V 各 4 字节
        let f = DecodedYuvFrame {
            y: vec![100u8; 16],
            u: vec![50u8; 4],
            v: vec![150u8; 4],
            width: 4,
            height: 4,
        };
        let nv12 = f.to_nv12();

        assert_eq!(nv12.len(), 4 * 4 * 3 / 2, "NV12 总长应为 w*h*1.5");
        // Y 平面在前
        assert!(nv12[..16].iter().all(|&b| b == 100));
        // UV 交错：U0 V0 U1 V1 ...
        assert_eq!(nv12[16], 50, "第一个 U");
        assert_eq!(nv12[17], 150, "第一个 V");
        assert_eq!(nv12[18], 50, "第二个 U");
        assert_eq!(nv12[19], 150, "第二个 V");
    }

    #[test]
    fn nv12_handles_short_planes() {
        // U/V 平面缺失时应补 128（中性色）
        let f = DecodedYuvFrame {
            y: vec![80u8; 16],
            u: vec![],
            v: vec![],
            width: 4,
            height: 4,
        };
        let nv12 = f.to_nv12();
        assert_eq!(nv12.len(), 24);
        assert_eq!(nv12[16], 128, "缺少 U 应补中性值");
        assert_eq!(nv12[17], 128, "缺少 V 应补中性值");
    }
}
