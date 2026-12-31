//! 视频层
//!
//! 职责：
//! 1. 像素格式转换（RGB / RGBA / BGRA → NV12）
//! 2. 写入 OBS 虚拟摄像头共享内存
//!
//! 为什么这里不用 H.264 解码：解码由系统解码器（Media Foundation）完成，
//! 本 crate 只处理「解码后如何送到虚拟摄像头」这一段。

pub mod yuv;

#[cfg(windows)]
pub mod obs;

#[cfg(windows)]
pub use obs::{is_installed as obs_camera_installed, ObsVirtualCam};

pub use yuv::{rgb_to_nv12, transform_nv12, Nv12Frame, PixelFormat, Rgb};

/// 视频输出目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoSink {
    /// OBS 虚拟摄像头（需要 OBS 已安装）
    ObsVirtualCamera,
    /// 仅预览，不输出到系统
    PreviewOnly,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_frame_default_is_black() {
        let f = Nv12Frame::new(16, 16);
        assert!(f.y.iter().all(|&v| v == 0), "新帧应为黑色（Y=0）");
        assert!(f.uv.iter().all(|&v| v == 128), "色度中心值 128");
    }
}
