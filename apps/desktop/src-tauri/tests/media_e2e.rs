//! 完整媒体链路端到端测试
//!
//! 模拟真实场景：
//!   手机编码 H.264 → 分片 → 真实 UDP → 桌面端重组 → 解码 → NV12 帧
//!
//! 这是「手机变成电脑摄像头」的完整验证。

use std::time::Duration;

use linkcast_desktop_lib::pipeline::{MediaPipeline, MEDIA_PORT_IN};
use linkcast_transport::packet::MediaKind;
use linkcast_transport::sender::MediaSender;

fn load_test_stream() -> Option<Vec<u8>> {
    let path = std::env::temp_dir().join("linkcast-h264-test").join("test.h264");
    std::fs::read(path).ok()
}

#[tokio::test]
async fn full_pipeline_decodes_real_h264_to_nv12() {
    let Some(stream) = load_test_stream() else {
        eprintln!("跳过：无 H.264 测试码流");
        return;
    };

    // 创建带输出队列的管线，这样能收到解码后的 NV12 帧
    let (video_tx, video_rx) = std::sync::mpsc::sync_channel::<linkcast_video::Nv12Frame>(8);

    let mut pipeline = match MediaPipeline::start_with_outputs(
        1280,
        720,
        30,
        Some(video_tx),
        None,
    )
    .await
    {
        Ok(p) => p,
        Err(e) => {
            eprintln!("跳过：管线启动失败（{e}）");
            return;
        }
    };

    // 模拟手机编码器的输出行为：
    // 每个"帧" = 一组 NAL（关键帧含 SPS/PPS/IDR，普通帧含单个 slice）。
    // 这正是 MediaCodec 送出的数据形态，也是解码器期望的输入单位。
    let nals = linkcast_codec::split_annexb(&stream);
    let mut frames: Vec<Vec<u8>> = Vec::new();
    let mut current: Vec<u8> = Vec::new();

    for nal in &nals {
        let mut one = Vec::with_capacity(nal.data.len() + 4);
        one.extend_from_slice(&[0, 0, 0, 1]);
        one.extend_from_slice(nal.data);

        match nal.nal_type {
            linkcast_codec::NalType::Sps | linkcast_codec::NalType::Pps => {
                // 参数集与后续的 IDR 属于同一个访问单元
                current.extend_from_slice(&one);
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

    println!("共 {} 个 NAL → 打包成 {} 帧", nals.len(), frames.len());

    let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    sock.connect(format!("127.0.0.1:{MEDIA_PORT_IN}")).await.unwrap();

    let mut sender = MediaSender::new();
    let mut sent_frames = 0;
    for (i, frame) in frames.iter().enumerate() {
        // 含 SPS（0x67）的帧是关键帧
        let is_key = frame.windows(5).any(|w| w == [0, 0, 0, 1, 0x67]);
        let dg = sender.prepare_frame(MediaKind::Video, (i * 33) as u32, is_key, frame);
        for d in &dg {
            sock.send(d).await.unwrap();
        }
        sent_frames += 1;
        // 模拟 30fps 节奏
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 等接收 + 解码
    tokio::time::sleep(Duration::from_millis(800)).await;

    let stats = pipeline.stats();
    println!(
        "发送 {sent_frames} 帧；收到 {} 包，{} 字节",
        stats.packets_received, stats.bytes_received
    );

    // 收集解码后的帧
    let mut decoded = Vec::new();
    while let Ok(f) = video_rx.try_recv() {
        decoded.push(f);
    }
    println!("解码出 {} 帧 NV12", decoded.len());

    assert!(stats.packets_received > 0, "应收到 UDP 包");
    assert!(!decoded.is_empty(), "应解码出至少一帧 NV12");

    let f = &decoded[0];
    println!("首帧 {}x{}", f.width, f.height);
    assert_eq!(f.width, 1280);
    assert_eq!(f.height, 720);
    assert_eq!(f.y.len() + f.uv.len(), 1280 * 720 * 3 / 2, "必须是有效 NV12");

    pipeline.stop();
}

#[tokio::test]
async fn pipeline_survives_packet_loss() {
    let Some(stream) = load_test_stream() else {
        eprintln!("跳过");
        return;
    };

    let (video_tx, _video_rx) = std::sync::mpsc::sync_channel::<linkcast_video::Nv12Frame>(8);
    let mut pipeline = match MediaPipeline::start_with_outputs(1280, 720, 30, Some(video_tx), None)
        .await
    {
        Ok(p) => p,
        Err(_) => {
            eprintln!("跳过");
            return;
        }
    };

    let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    sock.connect(format!("127.0.0.1:{MEDIA_PORT_IN}")).await.unwrap();

    let mut sender = MediaSender::new();
    // 丢掉 30% 的分片，模拟弱网
    for (i, chunk) in stream.chunks(8 * 1024).enumerate() {
        let dg = sender.prepare_frame(MediaKind::Video, (i * 33) as u32, i == 0, chunk);
        for (j, d) in dg.iter().enumerate() {
            if j % 3 == 0 && i > 0 {
                continue; // 丢包
            }
            let _ = sock.send(d).await;
        }
        tokio::time::sleep(Duration::from_millis(3)).await;
    }

    tokio::time::sleep(Duration::from_millis(600)).await;

    let stats = pipeline.stats();
    println!(
        "丢包测试：收到 {} 包，视频帧 {}/{}",
        stats.packets_received, stats.video_frames_in, stats.video_frames_dropped
    );

    // 关键：不应崩溃，且仍收到了数据
    assert!(stats.packets_received > 0);

    pipeline.stop();
}

#[tokio::test]
async fn audio_path_works() {
    let (audio_tx, audio_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(32);
    let mut pipeline = match MediaPipeline::start_with_outputs(640, 480, 30, None, Some(audio_tx))
        .await
    {
        Ok(p) => p,
        Err(_) => {
            eprintln!("跳过");
            return;
        }
    };

    let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    sock.connect(format!("127.0.0.1:{MEDIA_PORT_IN}")).await.unwrap();

    let mut sender = MediaSender::new();
    // 发 10 个音频包（模拟 200ms 的 Opus 数据）
    for i in 0..10 {
        let dg = sender.prepare_frame(
            MediaKind::MicUp,
            (i * 20) as u32,
            false,
            &vec![0xABu8; 80],
        );
        for d in &dg {
            sock.send(d).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    tokio::time::sleep(Duration::from_millis(400)).await;

    let mut audio_packets = 0;
    while audio_rx.try_recv().is_ok() {
        audio_packets += 1;
    }

    println!("收到 {} 个音频包", audio_packets);
    let stats = pipeline.stats();
    assert!(stats.audio_frames_in > 0, "应有音频帧进入");

    pipeline.stop();
}
