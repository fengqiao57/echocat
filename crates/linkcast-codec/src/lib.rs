//! 编解码层
//!
//! # 分层
//!
//! | 组件 | 作用 | 协议 |
//! |---|---|---|
//! | `h264` | Annex-B 分帧、SPS/PPS 缓存、SPS 分辨率解析 | — |
//! | `openh264_dec` | **主解码器**：Cisco OpenH264，纯软件，跨环境一致 | BSD-2 |
//! | `mf_decoder` | 备选解码器：Windows Media Foundation，可用则硬件加速 | — |
//!
//! # 为什么默认用 OpenH264
//!
//! Media Foundation 在部分 Windows 环境（精简系统、缺 Media Feature Pack、
//! 虚拟化环境）上会陷入 Stream Change 死循环，完全无法解出画面。
//! OpenH264 编译进二进制，不依赖系统组件，在所有 Windows 上行为一致。
//!
//! 这符合本项目的核心约束：**必须在任何用户的电脑上都能用**。

pub mod h264;
pub mod openh264_dec;

#[cfg(windows)]
pub mod mf_decoder;

pub use h264::{split_annexb, NalType, NalUnit, ParameterSets};
pub use openh264_dec::{DecodedYuvFrame, OpenH264Decoder};

/// 解码器类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[derive(Default)]
pub enum DecoderKind {
    /// Cisco OpenH264（默认，稳定）
    #[default]
    OpenH264,
    /// Windows Media Foundation（可选，可能硬件加速）
    MediaFoundation,
}

