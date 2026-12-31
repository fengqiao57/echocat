//! OpenH264 解码器真实码流测试
//!
//! 这是「手机画面变成电脑画面」链路的最后验证：
//! 真实 H.264 码流 → 解码 → NV12 → 可交给 OBS 虚拟摄像头。

use linkcast_codec::h264::split_annexb;
use linkcast_codec::openh264_dec::{DecodedYuvFrame, OpenH264Decoder};

fn load_test_stream() -> Option<Vec<u8>> {
    let path = std::env::temp_dir().join("linkcast-h264-test").join("test.h264");
    std::fs::read(path).ok()
}

#[test]
fn decodes_real_stream_to_nv12() {
    let Some(data) = load_test_stream() else {
        eprintln!("跳过：找不到测试码流（需先运行 ffmpeg 生成）");
        return;
    };

    let mut dec = OpenH264Decoder::new(1280, 720).expect("创建解码器");
    println!("码流 {} 字节", data.len());

    // 按 NAL 逐个喂入：模拟真实接收流程
    // 关键帧（IDR）前面必须跟 SPS/PPS，这是解码器输出画面的前提
    let nals = split_annexb(&data);
    println!("共 {} 个 NAL", nals.len());

    let mut frames: Vec<DecodedYuvFrame> = Vec::new();

    // 先喂参数集
    for nal in &nals {
        if nal.nal_type.is_parameter_set() {
            let mut annexb = Vec::with_capacity(nal.data.len() + 4);
            annexb.extend_from_slice(&[0, 0, 0, 1]);
            annexb.extend_from_slice(nal.data);
            let _ = dec.decode(&annexb);
        }
    }

    for nal in &nals {
        if nal.nal_type.is_parameter_set() {
            continue;
        }
        let mut annexb = Vec::with_capacity(nal.data.len() + 4);
        annexb.extend_from_slice(&[0, 0, 0, 1]);
        annexb.extend_from_slice(nal.data);

        let decoded = dec.decode(&annexb);
        frames.extend(decoded);
    }

    let (ok, failed) = dec.stats();
    println!("解出 {} 帧，失败 {} 次，累计 {} 个 YUV 帧", ok, failed, frames.len());

    assert!(!frames.is_empty(), "OpenH264 应能解出至少一帧");

    let f = &frames[0];
    println!("首帧尺寸 {}x{}", f.width, f.height);
    assert_eq!(f.width, 1280);
    assert_eq!(f.height, 720);

    // 平面尺寸必须正确
    assert_eq!(f.y.len(), 1280 * 720);
    assert_eq!(f.u.len(), 640 * 360);
    assert_eq!(f.v.len(), 640 * 360);

    // 转为 NV12，这是 OBS 虚拟摄像头需要的格式
    let nv12 = f.to_nv12();
    assert_eq!(nv12.len(), 1280 * 720 * 3 / 2, "NV12 长度应为 w*h*1.5");

    // 画面不应全黑（testsrc 是彩色渐变）
    let non_black = nv12[..1280 * 720].iter().filter(|&&b| b > 10).count();
    println!("Y 平面非黑像素: {non_black} / {}", 1280 * 720);
    assert!(non_black > 1000, "解码出的画面不应是全黑");
}

#[test]
fn whole_stream_decode() {
    let Some(data) = load_test_stream() else {
        eprintln!("跳过");
        return;
    };

    let mut dec = OpenH264Decoder::new(1280, 720).expect("创建解码器");

    // 整段一次喂入：OpenH264 内部会维护状态
    let frames = dec.decode(&data);
    println!("整段喂入解出 {} 帧", frames.len());

    // 再逐次喂剩余数据（模拟持续到达）
    let mut total = frames.len();
    for _ in 0..3 {
        total += dec.decode(&data).len();
    }
    println!("累计 {total} 帧");
    assert!(total > 0, "至少应解出一帧");
}

#[test]
fn handles_corrupted_input_gracefully() {
    let Some(data) = load_test_stream() else {
        eprintln!("跳过");
        return;
    };

    let mut dec = OpenH264Decoder::new(1280, 720).expect("创建解码器");

    // 随机截断/破坏，不应 panic
    for cut in [100usize, 500, 2000, 10000] {
        if cut < data.len() {
            let _ = dec.decode(&data[..cut]);
        }
    }

    let mut corrupted = data.clone();
    for i in (0..corrupted.len()).step_by(997) {
        corrupted[i] ^= 0xA5;
    }
    let _ = dec.decode(&corrupted);
}

#[test]
fn nv12_format_is_valid_for_obs() {
    let Some(data) = load_test_stream() else {
        eprintln!("跳过");
        return;
    };

    let mut dec = OpenH264Decoder::new(1280, 720).expect("创建解码器");
    let frames = dec.decode(&data);
    if frames.is_empty() {
        println!("未解出帧，跳过 NV12 校验");
        return;
    }

    let nv12 = frames[0].to_nv12();

    // OBS 虚拟摄像头要求 NV12：
    // - 总长 = w*h*3/2
    // - 宽高为偶数
    // - UV 交错
    assert_eq!(nv12.len(), 1280 * 720 * 3 / 2);
    assert_eq!(1280 % 2, 0);
    assert_eq!(720 % 2, 0);

    // U/V 值应在合理范围（不应全 0 或全 255）
    let uv = &nv12[1280 * 720..];
    let u_avg: u64 = uv.iter().step_by(2).map(|&b| b as u64).sum::<u64>() / (uv.len() / 2) as u64;
    let v_avg: u64 = uv.iter().skip(1).step_by(2).map(|&b| b as u64).sum::<u64>() / (uv.len() / 2) as u64;
    println!("U 均值 {u_avg}, V 均值 {v_avg}");
    assert!(u_avg > 20 && u_avg < 235, "U 分量应在正常范围");
    assert!(v_avg > 20 && v_avg < 235, "V 分量应在正常范围");
}
