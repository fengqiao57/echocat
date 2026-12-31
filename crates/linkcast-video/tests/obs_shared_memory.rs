//! OBS 虚拟摄像头共享内存的真实集成测试
//!
//! 验证能否创建 `OBSVirtualCamVideo` 映射并写入帧。
//! 若本机未安装 OBS，测试仍能验证「我们的写入端工作正常」，
//! 只是没有消费者读取（这本身是合法的：写进去就等着驱动来取）。

#![cfg(windows)]

use linkcast_video::obs::{compute_layout, is_installed, ObsVirtualCam, QueueState, HEADER_SIZE};
use linkcast_video::yuv::{rgb_to_nv12, Nv12Frame, PixelFormat};

#[test]
fn obs_camera_detection_reports_status() {
    let installed = is_installed();
    println!("OBS 虚拟摄像头已安装: {installed}");
    // 无论是否安装，检测函数都应有确定结果而不 panic
    let _ = installed;
}

#[test]
fn creates_shared_memory_and_writes_frames() {
    let w = 640;
    let h = 480;

    let mut cam = match ObsVirtualCam::open(w, h, 30) {
        Ok(c) => c,
        Err(e) => {
            // 已有其他进程占用同名映射是正常情况（OBS 自己在跑）
            eprintln!("跳过：无法创建共享内存（{e}）");
            return;
        }
    };

    assert_eq!(cam.width(), w);
    assert_eq!(cam.height(), h);
    assert_eq!(cam.state(), QueueState::Ready, "打开后应进入 READY");

    // 构造一张渐变图，转 NV12 后写入
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let r = (x * 255 / w) as u8;
            let g = (y * 255 / h) as u8;
            let b = 128u8;
            rgb.extend_from_slice(&[r, g, b]);
        }
    }
    let nv12 = rgb_to_nv12(&rgb, w * 3, w, h, PixelFormat::Rgb24).unwrap();
    assert_eq!(nv12.len(), w * h * 3 / 2);

    // 连续写多帧，模拟真实推流
    for i in 0..5 {
        assert!(cam.write_frame(&nv12), "第 {i} 帧应写入成功");
    }

    cam.stop();
    assert_eq!(cam.state(), QueueState::Stopping);
}

#[test]
fn rejects_odd_dimensions() {
    // NV12 要求偶数宽高，奇数应明确拒绝而非静默出错
    let r = ObsVirtualCam::open(641, 481, 30);
    assert!(r.is_err(), "奇数分辨率应被拒绝");
}

#[test]
fn rejects_zero_dimensions() {
    assert!(ObsVirtualCam::open(0, 0, 30).is_err());
}

#[test]
fn rejects_mismatched_frame() {
    let Ok(mut cam) = ObsVirtualCam::open(320, 240, 30) else {
        eprintln!("跳过：共享内存被占用");
        return;
    };
    // 尺寸不符的帧应被拒绝
    let wrong = Nv12Frame::new(640, 480);
    assert!(!cam.write_frame(&wrong), "尺寸不匹配应返回 false");

    let right = Nv12Frame::new(320, 240);
    assert!(cam.write_frame(&right), "尺寸匹配应成功");
}

#[test]
fn layout_is_32_byte_aligned() {
    let (offsets, total) = compute_layout(1920, 1080);
    for (i, off) in offsets.iter().enumerate() {
        assert_eq!(off % 32, 0, "槽 {i} 偏移 {off} 未对齐");
        assert!(*off >= HEADER_SIZE, "槽 {i} 与头部重叠");
    }
    assert!(total > *offsets.last().unwrap());
}
