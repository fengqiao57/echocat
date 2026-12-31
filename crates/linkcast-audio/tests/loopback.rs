//! WASAPI 回环采集的真实测试
//!
//! 验证能否真的采集到系统正在播放的声音：
//! 用 `SpeakerPlayer` 向默认真实播放设备写一段 440Hz 测试音，
//! 同时从同一设备做回环采集，检查是否读到非静音数据。
//!
//! 没有真实播放设备（或只有虚拟声卡，按设计不回采）时跳过。

#![cfg(windows)]

use std::time::{Duration, Instant};

use linkcast_audio::wasapi::{LoopbackCapture, SpeakerPlayer};

#[test]
fn loopback_capture_reads_system_audio() {
    let mut cap = match LoopbackCapture::open_default() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("跳过：无法打开回环采集（{e}）");
            return;
        }
    };
    println!("回环格式: {:?}", cap.format());

    // 本机没有其他程序在放声音时，回环端点没有活动流，读不到数据。
    // 所以由测试自己往真实播放设备写一段测试音，让链路真正跑起来。
    // （WASAPI 接口不是 Send，必须在自己的线程里打开和写入。）
    let feeder = std::thread::spawn(move || {
        let mut player = match SpeakerPlayer::open_default() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("跳过播放：无法打开播放设备（{e}）");
                return;
            }
        };

        let sr = 48_000usize;
        let tone: Vec<u8> = (0..sr / 2)
            .flat_map(|i| {
                let v = ((i as f32 * 2.0 * std::f32::consts::PI * 440.0 / sr as f32).sin()
                    * 6000.0) as i16;
                v.to_le_bytes()
            })
            .collect();

        let chunk = 480 * 2; // 10ms
        let mut off = 0usize;
        let feed_deadline = Instant::now() + Duration::from_millis(800);
        while Instant::now() < feed_deadline {
            if off < tone.len() {
                let end = (off + chunk).min(tone.len());
                match player.write(&tone[off..end]) {
                    Ok(n) => off += n,
                    Err(_) => break,
                }
            } else {
                let _ = player.write_silence(480);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        player.stop();
    });

    let deadline = Instant::now() + Duration::from_millis(1500);
    let mut total_bytes = 0usize;
    let mut non_silent = 0usize;
    let mut reads = 0;

    while Instant::now() < deadline {
        match cap.read() {
            Ok(Some(data)) => {
                reads += 1;
                total_bytes += data.len();
                if data.iter().any(|&b| b != 0) {
                    non_silent += 1;
                }
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => {
                eprintln!("读取失败: {e}");
                break;
            }
        }
    }

    cap.stop();
    let _ = feeder.join();

    println!("采集 {reads} 次, {total_bytes} 字节, 其中 {non_silent} 次含非静音数据");

    assert!(
        total_bytes > 0,
        "回环采集应能读到数据流（即使静音也应有缓冲数据）"
    );
    assert!(
        non_silent > 0,
        "播放测试音后回环采集应读到非静音数据"
    );
}

#[test]
fn loopback_format_is_sane() {
    let Ok(cap) = LoopbackCapture::open_default() else {
        eprintln!("跳过：无音频设备");
        return;
    };
    let f = cap.format();
    println!("格式: {}Hz {}ch {}bit", f.sample_rate, f.channels, f.bits_per_sample);
    assert!(
        (8000..=192_000).contains(&f.sample_rate),
        "采样率应在合理范围: {}",
        f.sample_rate
    );
    assert!(f.channels >= 1 && f.channels <= 8, "声道数应合理");
    assert!(f.bits_per_sample >= 16, "位深应至少 16");
}
