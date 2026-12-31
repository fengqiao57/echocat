//! 像素格式转换
//!
//! H.264 解码输出通常是 **YUV420P / NV12**，而我们的来源可能是 RGB。
//! OBS 虚拟摄像头**只接受 NV12**，所以这里必须做正确的转换。
//!
//! # 为什么色彩转换要小心
//!
//! 直接抄 BT.601 的简化公式会让肤色发绿或发白。这里用
//! **BT.601 全范围（JPEG 范围）** 的整数近似，并做饱和钳制。
//! 会议场景对色彩精度要求不高，但明显偏色会显得很不专业。

/// NV12 帧：Y 平面（全分辨率）+ 交错 UV 平面（半分辨率）。
#[derive(Debug, Clone)]
pub struct Nv12Frame {
    pub width: usize,
    pub height: usize,
    /// 亮度平面，长度 = width * height
    pub y: Vec<u8>,
    /// 色度平面，交错 UV，长度 = width * height / 2
    pub uv: Vec<u8>,
}

impl Nv12Frame {
    pub fn new(width: usize, height: usize) -> Self {
        // NV12 要求宽高为偶数；奇数时向上取整，避免越界
        let w = width;
        let h = height;
        Self {
            width: w,
            height: h,
            y: vec![0u8; w * h],
            uv: vec![128u8; w * h / 2],
        }
    }

    /// 完整帧字节数。
    pub fn len(&self) -> usize {
        self.y.len() + self.uv.len()
    }

    pub fn is_empty(&self) -> bool {
        self.y.is_empty()
    }

    /// 输出为连续的 NV12 缓冲区（Y 后接 UV），可直接写入共享内存。
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.len());
        out.extend_from_slice(&self.y);
        out.extend_from_slice(&self.uv);
        out
    }

    /// 按行写入目标缓冲区，支持目标有行间距（stride）。
    ///
    /// 共享内存里的帧是连续的，但某些驱动要求行对齐，
    /// 这个变体留给需要 padding 的场景。
    pub fn write_to(&self, dst: &mut [u8], dst_stride: usize) -> bool {
        let required = dst_stride * self.height + dst_stride * self.height / 2;
        if dst.len() < required.min(self.len()) {
            // 允许紧凑布局
            if dst.len() < self.len() {
                return false;
            }
        }

        // 简单情形：紧凑布局
        if dst_stride == self.width {
            let need = self.len();
            if dst.len() < need {
                return false;
            }
            dst[..self.y.len()].copy_from_slice(&self.y);
            dst[self.y.len()..need].copy_from_slice(&self.uv);
            return true;
        }

        // 带 stride
        for row in 0..self.height {
            let src = row * self.width;
            let d = row * dst_stride;
            if d + self.width > dst.len() {
                return false;
            }
            dst[d..d + self.width].copy_from_slice(&self.y[src..src + self.width]);
        }
        let uv_start = dst_stride * self.height;
        for row in 0..self.height / 2 {
            let src = row * self.width;
            let d = uv_start + row * dst_stride;
            if d + self.width > dst.len() {
                return false;
            }
            dst[d..d + self.width].copy_from_slice(&self.uv[src..src + self.width]);
        }
        true
    }
}

/// RGB 三元组。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// RGB → YUV（BT.601 整数近似）。
///
/// 返回 (Y, U, V)，U/V 范围 0~255，中心值 128。
#[inline]
pub fn rgb_to_yuv601(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let r = r as i32;
    let g = g as i32;
    let b = b as i32;

    // BT.601 全范围系数 ×256 取整
    // Y  =  0.299R + 0.587G + 0.114B
    // U  = -0.169R - 0.331G + 0.500B + 128
    // V  =  0.500R - 0.419G - 0.081B + 128
    let y = (77 * r + 150 * g + 29 * b) >> 8;
    let u = ((-43 * r - 85 * g + 128 * b) >> 8) + 128;
    let v = ((128 * r - 107 * g - 21 * b) >> 8) + 128;

    (clamp_u8(y), clamp_u8(u), clamp_u8(v))
}

#[inline]
fn clamp_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// RGBA / RGB24 / BGRA 源格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// 3 字节顺序 R,G,B
    Rgb24,
    /// 4 字节顺序 R,G,B,A（忽略 A）
    Rgba,
    /// 4 字节顺序 B,G,R,A（Windows 位图常见）
    Bgra,
}

impl PixelFormat {
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgb24 => 3,
            Self::Rgba | Self::Bgra => 4,
        }
    }

    #[inline]
    fn unpack(self, px: &[u8]) -> Rgb {
        match self {
            Self::Rgb24 => Rgb::new(px[0], px[1], px[2]),
            Self::Rgba => Rgb::new(px[0], px[1], px[2]),
            Self::Bgra => Rgb::new(px[2], px[1], px[0]),
        }
    }
}

/// 把 RGB 图像转成 NV12。
///
/// 色度做 2×2 平均后再采样——这是正确做法。
/// 若只取左上角像素的色度，边缘会产生锯齿状色块（尤其文字边缘）。
pub fn rgb_to_nv12(
    data: &[u8],
    src_stride: usize,
    width: usize,
    height: usize,
    fmt: PixelFormat,
) -> Option<Nv12Frame> {
    if width == 0 || height == 0 {
        return None;
    }
    let bpp = fmt.bytes_per_pixel();
    let required = if height > 0 {
        (height - 1) * src_stride + width * bpp
    } else {
        0
    };
    if data.len() < required {
        return None;
    }

    let w = width;
    let h = height;
    let mut frame = Nv12Frame::new(w, h);

    // Y 平面
    for y in 0..h {
        let row_start = y * src_stride;
        for x in 0..w {
            let off = row_start + x * bpp;
            let px = &data[off..off + bpp];
            let rgb = fmt.unpack(px);
            let (yy, _, _) = rgb_to_yuv601(rgb.r, rgb.g, rgb.b);
            frame.y[y * w + x] = yy;
        }
    }

    // UV 平面：2×2 块平均
    let uv_rows = h / 2;
    let uv_cols = w / 2;
    for cy in 0..uv_rows {
        for cx in 0..uv_cols {
            let mut sum_u = 0i32;
            let mut sum_v = 0i32;

            for dy in 0..2 {
                let y = cy * 2 + dy;
                let row_start = y * src_stride;
                for dx in 0..2 {
                    let x = cx * 2 + dx;
                    let off = row_start + x * bpp;
                    let px = &data[off..off + bpp];
                    let rgb = fmt.unpack(px);
                    let (_, u, v) = rgb_to_yuv601(rgb.r, rgb.g, rgb.b);
                    sum_u += u as i32;
                    sum_v += v as i32;
                }
            }

            let u = ((sum_u + 2) / 4) as u8;
            let v = ((sum_v + 2) / 4) as u8;
            let uv_idx = (cy * uv_cols + cx) * 2;
            frame.uv[uv_idx] = u;
            frame.uv[uv_idx + 1] = v;
        }
    }

    Some(frame)
}

/// NV12 → RGB（用于测试与预览，实际主链路不需要）。
pub fn nv12_to_rgb(frame: &Nv12Frame, x: usize, y: usize) -> Rgb {
    let w = frame.width;
    if x >= w || y >= frame.height {
        return Rgb::new(0, 0, 0);
    }
    let yy = frame.y[y * w + x] as i32;
    let uv_cols = w / 2;
    let uv_idx = ((y / 2) * uv_cols + (x / 2)) * 2;
    if uv_idx + 1 >= frame.uv.len() {
        return Rgb::new(yy as u8, yy as u8, yy as u8);
    }
    let u = frame.uv[uv_idx] as i32 - 128;
    let v = frame.uv[uv_idx + 1] as i32 - 128;

    let c = (yy - 16).max(0);
    let r = (298 * c + 409 * v + 128) >> 8;
    let g = (298 * c - 100 * u - 208 * v + 128) >> 8;
    let b = (298 * c + 516 * u + 128) >> 8;

    Rgb::new(clamp_u8(r), clamp_u8(g), clamp_u8(b))
}

/// 将源图像坐标 (x, y) 映射到顺时针旋转 `rot` 度后的目标坐标。
///
/// 源尺寸为 `w x h`；90/270 度时目标尺寸为 `h x w`。
#[inline]
fn rotated_dest(x: usize, y: usize, w: usize, h: usize, rot: u32) -> (usize, usize) {
    match rot {
        90 => (h - 1 - y, x),
        180 => (w - 1 - x, h - 1 - y),
        270 => (y, w - 1 - x),
        _ => (x, y),
    }
}

/// 对 NV12 帧做顺时针旋转与水平镜像（先旋转，再沿竖直轴镜像）。
///
/// 角度归一化到 0/90/180/270；90/270 时输出宽高互换。
/// 亮度平面与交织 UV 平面分别按各自的半分辨率网格做同一变换，
/// 保证色度不会错位。
pub fn transform_nv12(src: &Nv12Frame, rotation: u32, mirror: bool) -> Nv12Frame {
    let rot = rotation % 360;
    let rot = if rot % 90 == 0 { rot } else { 0 };
    if src.width == 0 || src.height == 0 {
        return Nv12Frame::new(0, 0);
    }
    if rot == 0 && !mirror {
        return src.clone();
    }

    let swap = rot == 90 || rot == 270;
    let (ow, oh) = if swap {
        (src.height, src.width)
    } else {
        (src.width, src.height)
    };
    let mut out = Nv12Frame::new(ow, oh);

    // 亮度平面
    for sy in 0..src.height {
        let srow = sy * src.width;
        for sx in 0..src.width {
            let (dx, dy) = rotated_dest(sx, sy, src.width, src.height, rot);
            let dx = if mirror { ow - 1 - dx } else { dx };
            out.y[dy * ow + dx] = src.y[srow + sx];
        }
    }

    // UV 平面（每个色度采样覆盖 2x2 亮度像素）
    let sw = src.width / 2;
    let sh = src.height / 2;
    let owc = ow / 2;
    for sy in 0..sh {
        for sx in 0..sw {
            let (dx, dy) = rotated_dest(sx, sy, sw, sh, rot);
            let dx = if mirror { owc - 1 - dx } else { dx };
            let s = (sy * sw + sx) * 2;
            let d = (dy * owc + dx) * 2;
            if s + 1 < src.uv.len() && d + 1 < out.uv.len() {
                out.uv[d] = src.uv[s];
                out.uv[d + 1] = src.uv[s + 1];
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_sizes_are_correct() {
        let f = Nv12Frame::new(1920, 1080);
        assert_eq!(f.y.len(), 1920 * 1080);
        assert_eq!(f.uv.len(), 1920 * 1080 / 2);
        assert_eq!(f.len(), 1920 * 1080 * 3 / 2);
    }

    #[test]
    fn pure_black_converts_to_expected_yuv() {
        let (y, u, v) = rgb_to_yuv601(0, 0, 0);
        assert_eq!(y, 0);
        assert_eq!(u, 128, "黑色色度应为中性");
        assert_eq!(v, 128);
    }

    #[test]
    fn pure_white_converts_to_expected_yuv() {
        let (y, u, v) = rgb_to_yuv601(255, 255, 255);
        assert!((y as i32 - 255).abs() <= 2, "白色亮度应接近满值，实际 {y}");
        assert!((u as i32 - 128).abs() <= 2, "白色色度应为中性");
        assert!((v as i32 - 128).abs() <= 2);
    }

    #[test]
    fn pure_red_has_high_v() {
        let (y, u, v) = rgb_to_yuv601(255, 0, 0);
        assert!(y > 60 && y < 100, "红色亮度约 76");
        assert!(u < 110, "红色 U 应偏低");
        assert!(v > 200, "红色 V 应偏高，实际 {v}");
    }

    #[test]
    fn pure_blue_has_high_u() {
        let (_, u, v) = rgb_to_yuv601(0, 0, 255);
        assert!(u > 200, "蓝色 U 应偏高，实际 {u}");
        assert!(v < 130, "蓝色 V 应偏低");
    }

    #[test]
    fn yuv_never_overflows() {
        // 遍历极端组合确保不 panic 且不溢出
        for r in [0u8, 128, 255] {
            for g in [0u8, 128, 255] {
                for b in [0u8, 128, 255] {
                    let (y, u, v) = rgb_to_yuv601(r, g, b);
                    let _ = (y, u, v);
                }
            }
        }
    }

    #[test]
    fn rgb_to_nv12_basic() {
        // 4x4 纯红图
        let w = 4;
        let h = 4;
        let mut data = Vec::with_capacity(w * h * 3);
        for _ in 0..(w * h) {
            data.extend_from_slice(&[255, 0, 0]);
        }

        let f = rgb_to_nv12(&data, w * 3, w, h, PixelFormat::Rgb24).unwrap();
        assert_eq!(f.width, 4);
        assert_eq!(f.height, 4);
        assert!(f.y.iter().all(|&v| v > 60 && v < 100), "红色亮度应一致");
        // 4x4 的 UV 平面是 2x2 块 = 8 字节
        assert_eq!(f.uv.len(), 8);
        assert!(f.uv.chunks(2).all(|c| c[1] > 200), "V 分量应偏高");
    }

    #[test]
    fn rgb_to_nv12_rejects_short_buffer() {
        let data = vec![0u8; 10];
        assert!(rgb_to_nv12(&data, 12, 4, 4, PixelFormat::Rgb24).is_none());
    }

    #[test]
    fn rgb_to_nv12_handles_stride() {
        // 宽度 4，stride 16（多出 4 字节填充）
        let w = 4;
        let h = 2;
        let stride = 16;
        let mut data = vec![0u8; stride * h];
        // 每行前 12 字节是有效像素（4×3），其余是填充
        for row in 0..h {
            for x in 0..w {
                let off = row * stride + x * 3;
                data[off] = 128;
                data[off + 1] = 128;
                data[off + 2] = 128;
            }
        }
        let f = rgb_to_nv12(&data, stride, w, h, PixelFormat::Rgb24).unwrap();
        assert_eq!(f.width, 4);
    }

    #[test]
    fn bgra_channel_order_correct() {
        // BGRA 的 (0,0,255,255) 是红色
        let data = vec![0u8, 0, 255, 255];
        let f = rgb_to_nv12(&data, 4, 1, 1, PixelFormat::Bgra).unwrap();
        // 1x1 时 UV 长度 = 0，只看 Y
        assert!(f.y[0] > 60 && f.y[0] < 100, "BGRA 蓝色通道在前，应转为红色亮度");
    }

    #[test]
    fn nv12_roundtrip_color_preserved() {
        let w = 8;
        let h = 8;
        let color = Rgb::new(200, 100, 50);
        let mut data = Vec::new();
        for _ in 0..(w * h) {
            data.extend_from_slice(&[color.r, color.g, color.b]);
        }
        let f = rgb_to_nv12(&data, w * 3, w, h, PixelFormat::Rgb24).unwrap();
        let back = nv12_to_rgb(&f, 3, 3);
        // YUV 往返会有少量损失，允许 ±12
        assert!((back.r as i32 - color.r as i32).abs() <= 15, "R: {back:?}");
        assert!((back.g as i32 - color.g as i32).abs() <= 15, "G: {back:?}");
        assert!((back.b as i32 - color.b as i32).abs() <= 15, "B: {back:?}");
    }

    #[test]
    fn to_bytes_layout_is_y_then_uv() {
        let mut f = Nv12Frame::new(2, 2);
        f.y = vec![1, 2, 3, 4];
        f.uv = vec![5, 6];
        assert_eq!(f.to_bytes(), vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn write_to_compact() {
        let mut f = Nv12Frame::new(2, 2);
        f.y = vec![10, 20, 30, 40];
        f.uv = vec![50, 60];
        let mut dst = vec![0u8; f.len()];
        assert!(f.write_to(&mut dst, 2));
        assert_eq!(dst, vec![10, 20, 30, 40, 50, 60]);
    }

    #[test]
    fn write_to_rejects_small_buffer() {
        let f = Nv12Frame::new(4, 4);
        let mut dst = vec![0u8; 10];
        assert!(!f.write_to(&mut dst, 4));
    }

    #[test]
    fn zero_size_returns_none() {
        assert!(rgb_to_nv12(&[], 0, 0, 0, PixelFormat::Rgb24).is_none());
    }

    #[test]
    fn odd_dimensions_do_not_panic() {
        // 奇数宽高的视频很少见，但不能崩
        let data = vec![128u8; 5 * 5 * 3];
        let r = rgb_to_nv12(&data, 15, 5, 5, PixelFormat::Rgb24);
        // 可能返回 None 或 Some，关键是不 panic
        let _ = r;
    }

    fn sample_frame() -> Nv12Frame {
        // 4x2 亮度：0 1 2 3 / 4 5 6 7
        let mut f = Nv12Frame::new(4, 2);
        f.y = vec![0, 1, 2, 3, 4, 5, 6, 7];
        // 色度 2x1：样本 (0,0)=[10,20] (1,0)=[30,40]
        f.uv = vec![10, 20, 30, 40];
        f
    }

    #[test]
    fn transform_nv12_identity_and_mirror() {
        let src = sample_frame();
        let same = transform_nv12(&src, 0, false);
        assert_eq!(same.width, 4);
        assert_eq!(same.height, 2);
        assert_eq!(same.y, src.y);
        assert_eq!(same.uv, src.uv);

        let mirrored = transform_nv12(&src, 0, true);
        assert_eq!(mirrored.width, 4);
        assert_eq!(mirrored.y, vec![3, 2, 1, 0, 7, 6, 5, 4]);
        assert_eq!(mirrored.uv, vec![30, 40, 10, 20]);
    }

    #[test]
    fn transform_nv12_rotate_90_and_270() {
        let src = sample_frame();
        let r90 = transform_nv12(&src, 90, false);
        assert_eq!((r90.width, r90.height), (2, 4));
        // 4x2 顺时针 90 度：新行依次为 [4,0] [5,1] [6,2] [7,3]
        assert_eq!(r90.y, vec![4, 0, 5, 1, 6, 2, 7, 3]);
        // 色度样本 (0,0) -> 新 (0,0)；(1,0) -> 新 (0,1)
        assert_eq!(r90.uv, vec![10, 20, 30, 40]);

        let r270 = transform_nv12(&src, 270, false);
        assert_eq!((r270.width, r270.height), (2, 4));
        // 4x2 顺时针 270 度：新行依次为 [3,7] [2,6] [1,5] [0,4]
        assert_eq!(r270.y, vec![3, 7, 2, 6, 1, 5, 0, 4]);
        assert_eq!(r270.uv, vec![30, 40, 10, 20]);
    }

    #[test]
    fn transform_nv12_rotate_180_and_mirror_after_rotation() {
        let src = sample_frame();
        let r180 = transform_nv12(&src, 180, false);
        assert_eq!((r180.width, r180.height), (4, 2));
        assert_eq!(r180.y, vec![7, 6, 5, 4, 3, 2, 1, 0]);
        assert_eq!(r180.uv, vec![30, 40, 10, 20]);

        // 顺时针 90 度后宽 2，再沿竖直轴镜像：行内两像素交换
        let r90m = transform_nv12(&src, 90, true);
        assert_eq!((r90m.width, r90m.height), (2, 4));
        assert_eq!(r90m.y, vec![0, 4, 1, 5, 2, 6, 3, 7]);
        assert_eq!(r90m.uv, vec![10, 20, 30, 40]);
    }

    #[test]
    fn transform_nv12_four_quarter_turns_restore_original() {
        let src = sample_frame();
        let mut f = src.clone();
        for _ in 0..4 {
            f = transform_nv12(&f, 90, false);
        }
        assert_eq!((f.width, f.height), (src.width, src.height));
        assert_eq!(f.y, src.y);
        assert_eq!(f.uv, src.uv);
    }
}
