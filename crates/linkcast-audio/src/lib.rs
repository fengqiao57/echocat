//! 音频层
//!
//! # 职责
//!
//! 1. **枚举音频设备**：找出系统有哪些麦克风、扬声器、虚拟声卡
//! 2. **采集系统回环声音**（需求 A：戴耳机听 PC 声音）
//! 3. **写入虚拟声卡**（让会议软件把手机麦克风当输入）
//! 4. **播放到手机**（由 Android 端完成，本 crate 只负责 PC 侧）
//!
//! # 关键设计
//!
//! Windows 的这两件事都要走 WASAPI：
//! - 采集系统声音用 **loopback 模式的 render 端点**（不是 capture 端点）
//! - 写虚拟声卡用 render 端点（CABLE Input）
//!
//! 非 Windows 平台提供同名接口的空实现，保证核心逻辑可交叉编译与测试。

pub mod convert;
pub mod device;

#[cfg(windows)]
pub mod wasapi;

#[cfg(windows)]
pub mod echo_ref;

#[cfg(windows)]
pub mod process_loopback;

#[cfg(windows)]
pub use wasapi::{enumerate_devices, LoopbackCapture, SpeakerPlayer, VirtualMicWriter};

pub use convert::{FrameConverter, SampleFormat};
pub use device::{AudioDevice, DeviceInventory, DeviceKind};

/// 音频格式。统一用 48kHz 单声道 16bit 与 Opus 对齐。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
}

impl Default for AudioFormat {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 1,
            bits_per_sample: 16,
        }
    }
}

impl AudioFormat {
    /// 每秒字节数
    pub fn bytes_per_second(&self) -> usize {
        self.sample_rate as usize * self.channels as usize * (self.bits_per_sample as usize / 8)
    }

    /// 一帧（一个采样点所有声道）的字节数
    pub fn bytes_per_frame(&self) -> usize {
        self.channels as usize * (self.bits_per_sample as usize / 8)
    }
}

/// 音频错误。
#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("未找到设备: {0}")]
    DeviceNotFound(String),

    #[error("WASAPI 调用失败: {0}")]
    Wasapi(String),

    #[error("不支持的格式: {0:?}")]
    UnsupportedFormat(AudioFormat),

    #[error("当前平台不支持音频输出（仅在 Windows 完整实现）")]
    UnsupportedPlatform,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_format_matches_opus() {
        let f = AudioFormat::default();
        assert_eq!(f.sample_rate, 48_000, "Opus 原生采样率");
        assert_eq!(f.channels, 1, "会议场景单声道足够");
        assert_eq!(f.bits_per_sample, 16);
    }

    #[test]
    fn byte_rate_calculation() {
        let f = AudioFormat::default();
        // 48000 × 1 × 2 = 96000 B/s
        assert_eq!(f.bytes_per_second(), 96_000);
        assert_eq!(f.bytes_per_frame(), 2);
    }

    #[test]
    fn stereo_byte_rate() {
        let f = AudioFormat {
            sample_rate: 44_100,
            channels: 2,
            bits_per_sample: 16,
        };
        assert_eq!(f.bytes_per_second(), 44_100 * 4);
        assert_eq!(f.bytes_per_frame(), 4);
    }
}
