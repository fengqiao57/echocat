//! 进程级回环（ActivateAudioInterfaceAsync + VAD\Process_Loopback）真实测试
//!
//! 用 `SpeakerPlayer` 在**当前进程**里播放 440Hz 测试音，再用
//! `ProcessLoopbackCapture::open_for_pid(self_pid)`（包含当前进程）采集，
//! 应能读到非静音数据。验证激活路径、参数结构和采集循环都正常。

#![cfg(windows)]

use std::time::{Duration, Instant};

use linkcast_audio::process_loopback::ProcessLoopbackCapture;
use linkcast_audio::wasapi::SpeakerPlayer;

#[test]
fn process_loopback_captures_own_process_audio() {
    let mut cap = match ProcessLoopbackCapture::open_for_pid(std::process::id()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("跳过：进程回环不可用（{e}）");
            return;
        }
    };
    println!("进程回环格式: {:?}", cap.format());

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
        let chunk = 480 * 2;
        let mut off = 0usize;
        let deadline = Instant::now() + Duration::from_millis(900);
        while Instant::now() < deadline {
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
            Ok(None) => std::thread::sleep(Duration::from_millis(2)),
            Err(e) => {
                eprintln!("进程回环读取失败: {e}");
                break;
            }
        }
    }

    cap.stop();
    let _ = feeder.join();

    println!("进程回环采集 {reads} 次, {total_bytes} 字节, 其中 {non_silent} 次含非静音");
    assert!(total_bytes > 0, "进程回环应能读到数据流");
    assert!(non_silent > 0, "播放测试音后进程回环应读到非静音数据");
}
