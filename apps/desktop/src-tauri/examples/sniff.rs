//! 实时诊断：监听 UDP 47121，统计并分析视频包
//!
//! 用途：真机联调时确认「手机发来的视频包能否被正确解析」。
//!
//! 用法（先停掉桌面端，否则端口被占用）：
//!   cargo run -p linkcast-desktop --example sniff
//!
//! 它会打印：
//! - 收到多少包、多少字节
//! - 视频/音频包的比例
//! - 关键帧数量
//! - 能否重组出完整帧
//! - H.264 NAL 类型分布（判断 SPS/PPS 是否存在）

use std::time::{Duration, Instant};

use linkcast_transport::receiver::MediaReceiver;
use linkcast_transport::packet::{FragmentHeader, MediaKind};

fn main() -> anyhow::Result<()> {
    println!("╔══════════════════════════════════════════════════════╗");
    println!("║   LinkCast 媒体包实时诊断                            ║");
    println!("╚══════════════════════════════════════════════════════╝");
    println!();

    let sock = std::net::UdpSocket::bind("0.0.0.0:47121")?;
    sock.set_read_timeout(Some(Duration::from_millis(500)))?;
    println!("已监听 UDP 47121，等待手机数据...");
    println!("（先停掉桌面端，否则端口被占用）");
    println!();

    let mut receiver = MediaReceiver::new();
    let mut buf = vec![0u8; 2048];
    let start = Instant::now();

    let mut total_packets = 0u64;
    let mut total_bytes = 0u64;
    let mut video_packets = 0u64;
    let mut audio_packets = 0u64;
    let mut keyframe_packets = 0u64;
    let mut fec_packets = 0u64;

    let mut frames_ok = 0u64;
    let mut frames_failed = 0u64;
    let mut nal_types: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    let mut first_video_frame: Option<Vec<u8>> = None;

    // 只分析 20 秒
    while start.elapsed() < Duration::from_secs(20) {
        match sock.recv_from(&mut buf) {
            Ok((n, from)) => {
                total_packets += 1;
                total_bytes += n as u64;

                // 先看包头
                if let Some((header, _)) = FragmentHeader::decode(&buf[..n]) {
                    match header.frame.media {
                        MediaKind::Video => video_packets += 1,
                        MediaKind::MicUp => audio_packets += 1,
                        _ => {}
                    }
                    if header.frame.is_keyframe() {
                        keyframe_packets += 1;
                    }
                    if header.frame.flags & linkcast_transport::packet::flags::FEC != 0 {
                        fec_packets += 1;
                    }
                }

                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);

                receiver.on_datagram(&buf[..n], now);
                receiver.tick(now, false);

                while let Some(frame) = receiver.poll(now) {
                    if frame.media == MediaKind::Video {
                        frames_ok += 1;
                        if first_video_frame.is_none() {
                            first_video_frame = Some(frame.payload.clone());
                        }
                        // 分析 NAL 类型
                        for nal in linkcast_codec::split_annexb(&frame.payload) {
                            let name = format!("{:?}", nal.nal_type);
                            *nal_types.entry(name).or_insert(0) += 1;
                        }
                    }
                }

                if total_packets == 1 {
                    println!("收到首个包 from {from}（{n} 字节）");
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                receiver.tick(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0),
                    true,
                );
            }
            Err(e) => {
                eprintln!("接收错误: {e}");
                break;
            }
        }
    }

    // ---- 汇总 ----
    println!();
    println!("╔══════════════════════════════════════════════════════╗");
    println!("║   20 秒统计                                          ║");
    println!("╠══════════════════════════════════════════════════════╣");
    println!("║ 总包数        : {total_packets:<8}                           ║");
    println!("║ 总字节        : {:<8} KB                        ║", total_bytes / 1024);
    println!("║ 视频包        : {video_packets:<8}                           ║");
    println!("║ 音频包        : {audio_packets:<8}                           ║");
    println!("║ 关键帧包      : {keyframe_packets:<8}                           ║");
    println!("║ FEC 冗余包    : {fec_packets:<8}                           ║");
    println!("║ 重组成功帧    : {frames_ok:<8}                           ║");
    println!("║ 解码失败      : {frames_failed:<8}                           ║");
    println!("╚══════════════════════════════════════════════════════╝");

    if !nal_types.is_empty() {
        println!();
        println!("H.264 NAL 类型分布：");
        for (k, v) in &nal_types {
            println!("  {k:<12} : {v}");
        }
        let has_sps = nal_types.contains_key("Sps");
        let has_pps = nal_types.contains_key("Pps");
        println!();
        if has_sps && has_pps {
            println!("✓ 包含 SPS + PPS，解码器可以用");
        } else {
            println!("✗ 缺少 SPS/PPS！解码器无法工作");
        }
    }

    if let Some(f) = first_video_frame {
        println!();
        println!("首个视频帧：{} 字节", f.len());
        println!("前 32 字节: {}", &f[..32.min(f.len())]
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" "));
        let starts_annexb = f.len() >= 4 && f[0] == 0 && f[1] == 0 && f[2] == 0 && f[3] == 1;
        println!(
            "起始码格式: {}",
            if starts_annexb { "✓ Annex-B (00 00 00 01)" } else { "✗ 不是 Annex-B！" }
        );
    }

    Ok(())
}
