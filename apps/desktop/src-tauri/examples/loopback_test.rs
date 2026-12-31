//! 无界面端到端验证：电脑端服务 + 模拟手机同时跑
//!
//! 这个示例把「电脑端信令服务 + 媒体管线」和「模拟手机」跑在同一进程里，
//! 用于在没有真机、也不想开 GUI 的情况下验证整条链路。
//!
//! 用法：
//!   cargo run -p linkcast-desktop --example loopback_test

use std::time::Duration;


use linkcast_transport::packet::MediaKind;
use linkcast_transport::sender::MediaSender;

use linkcast_desktop_lib::pipeline::MediaPipeline;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    println!("╔══════════════════════════════════════════════╗");
    println!("║   LinkCast 端到端链路验证                    ║");
    println!("╚══════════════════════════════════════════════╝\n");

    // ---- 1. 启动媒体管线（电脑端接收） ----
    let (video_tx, video_rx) = std::sync::mpsc::sync_channel::<linkcast_video::Nv12Frame>(8);
    let mut pipeline = MediaPipeline::start_with_outputs(1280, 720, 30, Some(video_tx), None).await?;
    println!("[电脑端] 媒体管线已启动，监听 UDP 47121\n");

    // 后台收集解码帧
    let received = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let recv_clone = received.clone();
    std::thread::spawn(move || {
        while let Ok(_frame) = video_rx.recv() {
            recv_clone.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });

    // ---- 2. 加载测试码流 ----
    let stream_path = std::env::temp_dir()
        .join("linkcast-h264-test")
        .join("test.h264");
    let stream = match std::fs::read(&stream_path) {
        Ok(s) => s,
        Err(_) => {
            println!("[准备] 生成测试码流...");
            generate_test_stream(&stream_path)?;
            std::fs::read(&stream_path)?
        }
    };
    println!("[手机端] 加载码流 {} 字节", stream.len());

    // 切分为帧
    let nals = linkcast_codec::split_annexb(&stream);
    let mut frames: Vec<Vec<u8>> = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    for nal in &nals {
        let mut one = Vec::with_capacity(nal.data.len() + 4);
        one.extend_from_slice(&[0, 0, 0, 1]);
        one.extend_from_slice(nal.data);
        match nal.nal_type {
            linkcast_codec::NalType::Sps | linkcast_codec::NalType::Pps => {
                current.extend_from_slice(&one)
            }
            _ => {
                current.extend_from_slice(&one);
                frames.push(std::mem::take(&mut current));
            }
        }
    }
    if !current.is_empty() {
        frames.push(current);
    }
    println!("[手机端] 切分为 {} 帧\n", frames.len());

    // ---- 3. 模拟手机推流 ----
    let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
    sock.connect(format!("127.0.0.1:47121")).await?;
    let mut sender = MediaSender::new();

    println!("[手机端] 开始推流（模拟 30fps）...\n");
    let start = std::time::Instant::now();

    for round in 0..30 {
        for (i, frame) in frames.iter().enumerate() {
            let is_key = frame.windows(5).any(|w| w == [0, 0, 0, 1, 0x67]);
            let dg = sender.prepare_frame(
                MediaKind::Video,
                ((round * 100 + i) * 33) as u32,
                is_key,
                frame,
            );
            for d in &dg {
                let _ = sock.send(d).await;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }

        if round % 10 == 0 {
            let s = pipeline.stats();
            let decoded = received.load(std::sync::atomic::Ordering::Relaxed);
            println!(
                "  轮 {round:2}: 收到 {:5} 包 | 已解码 {:3} 帧 | {:.1} KB",
                s.packets_received,
                decoded,
                s.bytes_received as f64 / 1024.0
            );
        }
    }

    tokio::time::sleep(Duration::from_millis(500)).await;

    // ---- 4. 结果 ----
    let s = pipeline.stats();
    let decoded = received.load(std::sync::atomic::Ordering::Relaxed);
    let elapsed = start.elapsed();

    println!("\n╔══════════════════════════════════════════════╗");
    println!("║   结果                                       ║");
    println!("╠══════════════════════════════════════════════╣");
    println!("║ 发送帧数      : {:>6} 帧                    ║", sender.stats().frames_sent);
    println!("║ 发送分片      : {:>6} 片                    ║", sender.stats().fragments_sent);
    println!("║ 发送数据      : {:>6} KB                    ║", sender.stats().bytes_sent / 1024);
    println!("║ 收到数据包    : {:>6} 包                    ║", s.packets_received);
    println!("║ 收到数据      : {:>6} KB                    ║", s.bytes_received / 1024);
    println!("║ 视频帧进入    : {:>6} 帧                    ║", s.video_frames_in);
    println!("║ 解码成功      : {:>6} 帧                    ║", decoded);
    println!("║ 抖动缓冲      : {:>6} ms                    ║", s.jitter_depth_ms);
    println!("║ 耗时          : {:>6.1} 秒                  ║", elapsed.as_secs_f64());
    println!("╚══════════════════════════════════════════════╝\n");

    pipeline.stop();

    // ---- 5. 判定 ----
    if s.packets_received > 0 && decoded > 0 {
        println!("✓ 链路验证通过：手机画面已成功解码为电脑可用的 NV12 帧");
        if s.video_frames_in > 0 {
            let loss = 1.0 - (decoded as f64 / s.video_frames_in as f64);
            println!("  帧完整率 {:.1}%（丢失/未完成 {:.1}%）", (1.0 - loss) * 100.0, loss * 100.0);
        }
        Ok(())
    } else {
        anyhow::bail!(
            "✗ 链路验证失败：包={} 解码帧={}",
            s.packets_received,
            decoded
        )
    }
}

/// 若没有测试码流则用 FFmpeg 生成。
fn generate_test_stream(target: &std::path::Path) -> anyhow::Result<()> {
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mp4 = target.with_extension("mp4");

    let status = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=1280x720:rate=30",
            "-t",
            "1",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "30",
            "-bf",
            "0",
        ])
        .arg(&mp4)
        .status()?;

    if !status.success() {
        anyhow::bail!("ffmpeg 生成 mp4 失败");
    }

    let status = std::process::Command::new("ffmpeg")
        .args(["-y", "-i"])
        .arg(&mp4)
        .args(["-c:v", "copy", "-bsf:v", "h264_mp4toannexb", "-f", "h264"])
        .arg(target)
        .status()?;

    if !status.success() {
        anyhow::bail!("ffmpeg 转换为 Annex-B 失败");
    }
    Ok(())
}


