//! 视频解码管线
//!
//! 把接收到的 H.264 帧解码成 NV12，再交给 OBS 虚拟摄像头。
//!
//! # 为什么单独一个模块
//!
//! 解码有状态（SPS/PPS 缓存、参考帧），且必须固定在一个线程上
//! （解码器不实现 Send）。这个模块把它封装成一个可驱动的对象，
//! 由管线在自己的线程里调用。

use linkcast_codec::openh264_dec::OpenH264Decoder;
use linkcast_video::Nv12Frame;

/// 解码统计。
#[derive(Debug, Clone, Copy, Default)]
pub struct DecodeStats {
    pub frames_in: u64,
    pub frames_out: u64,
    pub failures: u64,
    pub keyframes: u64,
    /// 最近一帧的解码耗时（微秒）
    pub last_decode_us: u64,
}

/// 视频解码器。
pub struct VideoDecoder {
    inner: OpenH264Decoder,
    stats: DecodeStats,
    width: u32,
    height: u32,
}

impl VideoDecoder {
    /// 创建解码器。宽高来自协商结果，用于初始化尺寸提示。
    pub fn new(width: u32, height: u32) -> anyhow::Result<Self> {
        let inner = OpenH264Decoder::new(width, height)?;
        Ok(Self {
            inner,
            stats: DecodeStats::default(),
            width,
            height,
        })
    }

    /// 解码一帧（H.264 Annex-B）。
    ///
    /// 返回解码出的 NV12 帧（通常 0 或 1 个）。
    /// 关键帧缺少 SPS/PPS 时会自动补齐——这是网络丢包后的必要容错。
    pub fn decode(&mut self, data: &[u8], is_keyframe: bool) -> Option<Nv12Frame> {
        self.stats.frames_in += 1;
        if is_keyframe {
            self.stats.keyframes += 1;
        }

        let start = std::time::Instant::now();
        let frames = self.inner.decode_with_parameter_sets(data, is_keyframe);
        self.stats.last_decode_us = start.elapsed().as_micros() as u64;

        let frame = frames.into_iter().next()?;

        // 更新真实分辨率（解码器可能发现与协商值不同）
        if frame.width != self.width || frame.height != self.height {
            log::info!(
                "解码分辨率更新: {}x{} → {}x{}",
                self.width,
                self.height,
                frame.width,
                frame.height
            );
            self.width = frame.width;
            self.height = frame.height;
        }

        self.stats.frames_out += 1;

        // YUV420P → NV12（OBS 虚拟摄像头要求的格式）
        Some(Nv12Frame {
            width: frame.width as usize,
            height: frame.height as usize,
            y: frame.y,
            uv: {
                // 把独立的 U/V 平面交错成 UV
                let uv_len = (frame.width as usize / 2) * (frame.height as usize / 2);
                let mut uv = Vec::with_capacity(uv_len * 2);
                for i in 0..uv_len {
                    uv.push(frame.u.get(i).copied().unwrap_or(128));
                    uv.push(frame.v.get(i).copied().unwrap_or(128));
                }
                uv
            },
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn stats(&self) -> DecodeStats {
        self.stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load_test_stream() -> Option<Vec<u8>> {
        let path = std::env::temp_dir().join("linkcast-h264-test").join("test.h264");
        std::fs::read(path).ok()
    }

    #[test]
    fn creates_and_decodes() {
        let Some(data) = load_test_stream() else {
            eprintln!("跳过：无测试码流");
            return;
        };

        let mut dec = VideoDecoder::new(1280, 720).expect("创建解码器");
        let frame = dec.decode(&data, true);

        assert!(frame.is_some(), "真实码流应能解出一帧");
        let f = frame.unwrap();
        assert_eq!(f.width, 1280);
        assert_eq!(f.height, 720);
        assert_eq!(f.y.len(), 1280 * 720);
        assert_eq!(f.uv.len(), 1280 * 720 / 2);
        // NV12 总长
        assert_eq!(f.y.len() + f.uv.len(), 1280 * 720 * 3 / 2);

        assert_eq!(dec.stats().frames_in, 1);
        assert!(dec.stats().frames_out >= 1);
    }

    #[test]
    fn handles_garbage() {
        let mut dec = VideoDecoder::new(640, 480).unwrap();
        assert!(dec.decode(&[0xFF; 500], true).is_none());
        assert_eq!(dec.stats().frames_in, 1);
    }

    #[test]
    fn dimension_reported() {
        let dec = VideoDecoder::new(1920, 1080).unwrap();
        assert_eq!(dec.dimensions(), (1920, 1080));
    }
}
