//! 虚拟声卡回环 + 回声抵消的真实测试。
//!
//! 场景：默认播放设备是 VB-Cable（电脑没接耳机时的典型情况）。
//! 手机麦克风通过 `VirtualMicWriter::open_for_mic` 写进 `CABLE Input`，
//! 系统声音（这里用 1kHz 测试音模拟）也混在同一个端点。
//!
//! 断言：
//! 1. 只有麦克风时，`MicEchoCanceller` 能把回环里的麦克风基本消干净；
//! 2. 麦克风 + 系统声音同时存在时，抵消后系统声音完整保留，不产生明显损失。

#![cfg(windows)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use linkcast_audio::echo_ref::MicEchoCanceller;
use linkcast_audio::enumerate_devices;
use linkcast_audio::wasapi::{LoopbackCapture, VirtualMicWriter};

const SR: usize = 48_000;

/// 模拟真实输出线程：每 2ms 把缓冲补到 20ms，没有源数据时补静音，
/// 这样设备端是一条连续不断的流，参考时间轴与回放帧严格一一对应。
fn write_stream<F>(
    dev_id: String,
    record_ref: bool,
    total_frames: usize,
    duration_ms: u64,
    source: F,
    recorded: Option<Arc<Mutex<Vec<i16>>>>,
) where
    F: Fn(usize) -> i16 + Send + 'static,
{
    let mut w = if record_ref {
        match VirtualMicWriter::open_for_mic(&dev_id) {
            Ok(w) => w,
            Err(_) => return,
        }
    } else {
        match VirtualMicWriter::open(&dev_id) {
            Ok(w) => w,
            Err(_) => return,
        }
    };
    let target_frames = SR * 20 / 1000;
    let start = Instant::now();
    let mut next_index = 0usize;
    while start.elapsed() < Duration::from_millis(duration_ms) {
        let padding = w.buffered_frames();
        if padding < target_frames {
            let need = target_frames - padding;
            let mut mono: Vec<i16> = Vec::with_capacity(need);
            for _ in 0..need {
                let s = if next_index < total_frames {
                    source(next_index)
                } else {
                    0
                };
                next_index += 1;
                mono.push(s);
            }
            let bytes: Vec<u8> = mono.iter().flat_map(|s| s.to_le_bytes()).collect();
            match w.write(&bytes) {
                Ok(n) if n > 0 => {
                    let consumed = n / 2;
                    if let Some(rec) = &recorded {
                        rec.lock().unwrap().extend_from_slice(&mono[..consumed]);
                    }
                    next_index -= need - consumed;
                }
                _ => {
                    next_index -= need;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    w.stop();
}

fn write_tone(dev_id: String, freq: f32, amp: f32, ms: u64) {
    let total = SR * ms as usize / 1000;
    write_stream(
        dev_id,
        false,
        total,
        ms,
        move |i| ((i as f32 * 2.0 * std::f32::consts::PI * freq / SR as f32).sin() * amp) as i16,
        None,
    );
}

fn write_noise(dev_id: String, ms: u64, recorded: Option<Arc<Mutex<Vec<i16>>>>) {
    let total = SR * ms as usize / 1000;
    write_stream(
        dev_id,
        true,
        total,
        ms,
        move |i| {
            // 32 位雪崩哈希，避免短周期噪声造成相关伪峰
            let mut z = (i as u32).wrapping_add(0x9e37_79b9);
            z = (z ^ (z >> 16)).wrapping_mul(0x85eb_ca6b);
            z = (z ^ (z >> 13)).wrapping_mul(0xc2b2_ae35);
            z ^= z >> 16;
            (((z >> 16) as i32 - 32768) as f32 / 32768.0 * 5000.0) as i16
        },
        recorded,
    );
}

fn write_speech_like(dev_id: String, ms: u64, recorded: Option<Arc<Mutex<Vec<i16>>>>) {
    let total = SR * ms as usize / 1000;
    write_stream(
        dev_id,
        true,
        total,
        ms,
        move |i| {
            let t = i as f32 / SR as f32;
            let env = 0.55 + 0.45 * (2.0 * std::f32::consts::PI * 2.3 * t).sin();
            let mut v = 0.0f32;
            for k in 1..=6 {
                let f = 150.0 * k as f32;
                v += (2.0 * std::f32::consts::PI * f * t).sin() / k as f32;
            }
            v += 0.6 * (2.0 * std::f32::consts::PI * 330.0 * t).sin()
                * (0.5 + 0.5 * (2.0 * std::f32::consts::PI * 1.1 * t).cos());
            ((v * env * 1800.0) as i32).clamp(-32767, 32767) as i16
        },
        recorded,
    );
}

fn default_virtual_speaker() -> Option<(String, String)> {
    let inv = enumerate_devices().ok()?;
    let dev = inv.speakers.iter().find(|d| d.is_default)?;
    if linkcast_audio::wasapi::is_virtual_playback_device_name(&dev.name) {
        Some((dev.id.clone(), dev.name.clone()))
    } else {
        None
    }
}

/// 取回环数据第一声道的能量（累加，最后除以帧数再开方即 RMS）。
fn mono_energy(raw: &[u8], fmt: linkcast_audio::AudioFormat) -> f64 {
    let bps = (fmt.bits_per_sample / 8) as usize;
    let ch = fmt.channels as usize;
    let bpf = bps * ch;
    let frames = raw.len() / bpf;
    let mut sum = 0.0f64;
    for f in 0..frames {
        let off = f * bpf;
        let y = if bps == 4 {
            f32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]) as f64
        } else {
            i16::from_le_bytes([raw[off], raw[off + 1]]) as f64 / 32768.0
        };
        sum += y * y;
    }
    sum
}

fn run_case(with_system_tone: bool, speech_like: bool) -> Option<(f64, f64, usize)> {
    let (id, name) = default_virtual_speaker()?;
    println!("默认虚拟播放设备: {name}");
    let mut cap = LoopbackCapture::open_loopback_by_id(&id).ok()?;
    let fmt = cap.format();
    println!("回环格式: {fmt:?}");
    assert_eq!(fmt.sample_rate, 48_000, "VB-Cable 应为 48kHz");
    assert_eq!(fmt.bits_per_sample, 32, "VB-Cable 应为 32bit float");

    let mut canceller = MicEchoCanceller::new(&id, fmt);
    let mic_id = id.clone();
    let mic = std::thread::spawn(move || {
        if speech_like {
            write_speech_like(mic_id, 1500, None)
        } else {
            write_noise(mic_id, 1500, None)
        }
    });
    let sys = if with_system_tone {
        let sys_id = id.clone();
        Some(std::thread::spawn(move || {
            write_tone(sys_id, 1000.0, 5000.0, 1500)
        }))
    } else {
        None
    };

    let start = Instant::now();
    let mut raw_energy = 0.0f64;
    let mut post_energy = 0.0f64;
    let mut frames_measured = 0usize;
    while start.elapsed() < Duration::from_millis(1600) {
        match cap.read() {
            Ok(Some(mut data)) => {
                let elapsed_ms = start.elapsed().as_millis();
                let before = mono_energy(&data, fmt);
                let chunk_frames = data.len()
                    / ((fmt.bits_per_sample / 8) as usize * fmt.channels as usize);
                canceller.process(&mut data);
                let after = mono_energy(&data, fmt);
                // 跳过前 600ms（锁定阶段），测量 600~1400ms 稳态
                if (600..=1400).contains(&elapsed_ms) {
                    raw_energy += before;
                    post_energy += after;
                    frames_measured += chunk_frames;
                }
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(1)),
            Err(e) => {
                eprintln!("回环读取失败: {e}");
                break;
            }
        }
    }
    cap.stop();
    let _ = mic.join();
    if let Some(s) = sys {
        let _ = s.join();
    }

    let raw_rms = (raw_energy / frames_measured.max(1) as f64).sqrt();
    let post_rms = (post_energy / frames_measured.max(1) as f64).sqrt();
    println!(
        "系统音={} 原始 RMS={raw_rms:.5} 处理后 RMS={post_rms:.5}（共 {frames_measured} 帧）",
        if with_system_tone { "1kHz@5000" } else { "无" }
    );
    Some((raw_rms, post_rms, frames_measured))
}

#[test]
fn canceller_removes_own_mic_from_virtual_loopback() {
    let Some((raw_rms, post_rms, frames)) = run_case(false, false) else {
        eprintln!("跳过：当前默认播放设备不是虚拟声卡");
        return;
    };
    assert!(frames > 10_000, "测量帧数太少: {frames}");
    // 麦克风噪声 RMS 约 0.088；抵消后应基本归零
    assert!(raw_rms > 0.03, "没测到麦克风回环信号，原始 RMS={raw_rms}");
    assert!(
        post_rms < 0.015,
        "麦克风应被基本抵消，处理后 RMS={post_rms}（原始 {raw_rms}）"
    );
}

#[test]
fn canceller_preserves_system_audio() {
    let Some((raw_rms, post_rms, frames)) = run_case(true, false) else {
        eprintln!("跳过：当前默认播放设备不是虚拟声卡");
        return;
    };
    assert!(frames > 10_000, "测量帧数太少: {frames}");
    // 1000Hz 幅度 5000 的正弦 RMS = 5000 / 32768 / sqrt(2) ≈ 0.1079
    let sys_rms = 5000.0 / 32768.0 / std::f32::consts::SQRT_2 as f64;
    assert!(raw_rms > 0.115, "混合信号原始 RMS 应包含麦克风: {raw_rms}");
    assert!(
        (post_rms - sys_rms).abs() < 0.02,
        "抵消后应保留系统声音，期望 RMS≈{sys_rms:.4}，实际 {post_rms:.4}（原始 {raw_rms:.4}）"
    );
}

#[test]
fn canceller_handles_speech_like_periodic_signal() {
    let Some((raw_rms, post_rms, frames)) = run_case(false, true) else {
        eprintln!("跳过：当前默认播放设备不是虚拟声卡");
        return;
    };
    assert!(frames > 10_000, "测量帧数太少: {frames}");
    assert!(raw_rms > 0.02, "没测到语音回环信号，原始 RMS={raw_rms}");
    assert!(
        post_rms < 0.012,
        "周期性语音信号也应被抵消，处理后 RMS={post_rms}（原始 {raw_rms}）"
    );
}
