//! 模拟手机端客户端 —— 用于在没有真机时验证整条链路
//!
//! 用法：
//!   cargo run -p linkcast-desktop --example fake_phone -- <电脑IP> <配对码>
//!
//! 它会：
//! 1. 通过信令连接到电脑
//! 2. 完成握手与协商
//! 3. 通过 UDP 推送真实的 H.264 码流
//!
//! 这样你可以在没有手机的情况下验证「电脑端能否显示画面」。

use std::time::Duration;

use linkcast_core::protocol::{
    AudioProfile, Capabilities, DeviceInfo, FeatureSet, Role, Signal, VideoProfile, SIGNALING_PORT,
};
use linkcast_core::signaling::Signaling;
use linkcast_transport::packet::MediaKind;
use linkcast_transport::sender::MediaSender;

/// 媒体端口（手机发往电脑）
const MEDIA_PORT_IN: u16 = 47121;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    env_logger::init();

    let args: Vec<String> = std::env::args().collect();
    let host = args.get(1).cloned().unwrap_or_else(|| "127.0.0.1".into());
    let code = args.get(2).cloned().unwrap_or_else(|| "000000".into());

    println!("=== LinkCast 模拟手机端 ===");
    println!("目标: {host}:{SIGNALING_PORT}");
    println!("配对码: {code}");

    // 1. 连接信令
    let addr = format!("{host}:{SIGNALING_PORT}");
    let mut sig = Signaling::from_stream(
        tokio::net::TcpStream::connect(&addr).await?,
    )?;
    println!("已连接信令服务器");

    // 2. Hello
    let phone = DeviceInfo::new("模拟手机", Role::Phone, Capabilities::phone());
    sig.send(&Signal::Hello {
        device: phone,
        pairing_code: code,
    })
    .await?;

    // 3. 等 Welcome
    let welcome = sig
        .recv(Duration::from_secs(5))
        .await?
        .ok_or_else(|| anyhow::anyhow!("等待 Welcome 超时"))?;

    match welcome {
        Signal::Welcome { paired, reason, .. } => {
            if !paired {
                anyhow::bail!(
                    "配对失败: {}",
                    reason.unwrap_or_else(|| "未知原因".into())
                );
            }
            println!("配对成功");
        }
        other => anyhow::bail!("未预期响应: {other:?}"),
    }

    // 4. 协商
    let video = VideoProfile::default();
    sig.send(&Signal::Negotiate {
        video: video.clone(),
        audio: AudioProfile::default(),
        features: FeatureSet::all(),
    })
    .await?;

    let neg = sig
        .recv(Duration::from_secs(5))
        .await?
        .ok_or_else(|| anyhow::anyhow!("等待协商超时"))?;
    match neg {
        Signal::Negotiated { video, .. } => {
            println!("协商完成: {}x{}@{}", video.width, video.height, video.fps);
        }
        other => anyhow::bail!("协商失败: {other:?}"),
    }

    sig.send(&Signal::Start).await?;
    println!("开始推流\n");

    // 5. 加载测试 H.264 码流
    let stream_path = std::env::temp_dir()
        .join("linkcast-h264-test")
        .join("test.h264");
    let stream = std::fs::read(&stream_path).map_err(|e| {
        anyhow::anyhow!(
            "读取测试码流失败: {e}\n请先运行:\n  \
             ffmpeg -f lavfi -i testsrc=size=1280x720:rate=30 -t 1 -pix_fmt yuv420p \
             -c:v libx264 -preset ultrafast -g 30 -bf 0 {}\n  \
             ffmpeg -i 上面生成的.mp4 -c:v copy -bsf:v h264_mp4toannexb -f h264 {}",
            stream_path.with_extension("mp4").display(),
            stream_path.display()
        )
    })?;
    println!("加载码流 {} 字节", stream.len());

    // 6. 按帧切分（模拟 MediaCodec 输出）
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
    println!("切分为 {} 帧\n", frames.len());

    // 7. UDP 发送
    let sock = tokio::net::UdpSocket::bind("0.0.0.0:0").await?;
    sock.connect(format!("{host}:{MEDIA_PORT_IN}")).await?;
    let mut sender = MediaSender::new();

    // 循环推流，模拟持续画面
    for round in 0..600 {
        for (i, frame) in frames.iter().enumerate() {
            let is_key = frame.windows(5).any(|w| w == [0, 0, 0, 1, 0x67]);
            let dg = sender.prepare_frame(
                MediaKind::Video,
                (round * 1000 + i) as u32 * 33,
                is_key,
                frame,
            );
            for d in &dg {
                let _ = sock.send(d).await;
            }
            tokio::time::sleep(Duration::from_millis(33)).await;
        }

        let s = sender.stats();
        if round % 5 == 0 {
            println!(
                "第 {round} 轮：已发 {} 帧 / {} 分片 / {} KB",
                s.frames_sent,
                s.fragments_sent,
                s.bytes_sent / 1024
            );
        }

        // 同时发一点音频（静音数据占位）
        for i in 0..3 {
            let dg = sender.prepare_frame(
                MediaKind::MicUp,
                0,
                false,
                &vec![0u8; 40],
            );
            let _ = i;
            for d in &dg {
                let _ = sock.send(d).await;
            }
        }
    }

    println!("\n推流结束");
    Ok(())
}
