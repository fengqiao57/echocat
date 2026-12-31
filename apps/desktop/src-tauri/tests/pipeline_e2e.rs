//! 媒体管线的端到端集成测试
//!
//! 验证「手机发送 → 真实 UDP → 桌面端接收」的完整链路。

#![cfg(test)]

use std::time::Duration;

use linkcast_desktop_lib::pipeline::{MediaPipeline, MEDIA_PORT_IN};
use linkcast_transport::packet::MediaKind;
use linkcast_transport::sender::MediaSender;

#[tokio::test]
async fn receives_real_udp_video_frames() {
    let Ok(mut pipeline) = MediaPipeline::start(640, 480, 30).await else {
        eprintln!("跳过：媒体端口被占用");
        return;
    };

    // 模拟手机端：构造并发送视频帧
    let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = format!("127.0.0.1:{MEDIA_PORT_IN}");
    sock.connect(&target).await.unwrap();

    let mut sender = MediaSender::new();
    let payload: Vec<u8> = (0..8000).map(|i| (i % 256) as u8).collect();
    let dg = sender.prepare_frame(MediaKind::Video, 1000, true, &payload);

    for d in &dg {
        sock.send(d).await.unwrap();
    }

    // 等接收线程处理
    tokio::time::sleep(Duration::from_millis(300)).await;

    let stats = pipeline.stats();
    assert!(
        stats.packets_received > 0,
        "应收到 UDP 包，实际 {}",
        stats.packets_received
    );
    assert_eq!(
        stats.packets_received,
        dg.len() as u64,
        "收到的包数应等于发送数"
    );
    assert!(stats.bytes_received > 0);

    pipeline.stop();
}

#[tokio::test]
async fn receives_real_udp_audio() {
    let Ok(mut pipeline) = MediaPipeline::start(640, 480, 30).await else {
        eprintln!("跳过：端口被占用");
        return;
    };

    let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    sock.connect(format!("127.0.0.1:{MEDIA_PORT_IN}")).await.unwrap();

    let mut sender = MediaSender::new();
    let dg = sender.prepare_frame(MediaKind::MicUp, 500, false, &[3u8; 120]);

    for d in &dg {
        sock.send(d).await.unwrap();
    }

    tokio::time::sleep(Duration::from_millis(300)).await;

    let stats = pipeline.stats();
    assert!(stats.packets_received > 0);
    pipeline.stop();
}

#[tokio::test]
async fn pipeline_stats_are_consistent() {
    let Ok(mut pipeline) = MediaPipeline::start(640, 480, 30).await else {
        eprintln!("跳过");
        return;
    };

    let s = pipeline.stats();
    // 初始状态应全为 0
    assert_eq!(s.packets_received, 0);
    assert_eq!(s.video_frames_in, 0);
    assert_eq!(s.audio_frames_in, 0);

    let out = pipeline.output_state();
    assert!(!out.video_active, "未显式启用前不应激活");

    pipeline.stop();
}

#[tokio::test]
async fn output_status_reflects_availability() {
    let Ok(mut pipeline) = MediaPipeline::start(640, 480, 30).await else {
        eprintln!("跳过");
        return;
    };

    // 本机是否装 OBS 决定返回值，但不应 panic
    let video_ok = pipeline.enable_video_output(640, 480, 30);
    println!("视频输出可用: {video_ok}");

    if video_ok {
        let st = pipeline.output_state();
        assert!(st.video_active, "启用后应显示激活");
    }

    pipeline.stop();
    // 停止后设备应释放
    let st = pipeline.output_state();
    assert!(!st.video_active);
}
