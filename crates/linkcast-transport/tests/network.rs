//! 传输层端到端集成测试
//!
//! 用真实 UDP socket 在回环上跑完整链路：
//! 发送端切帧 → 网络（可注入丢包）→ 接收端重组 → 交付。
//!
//! 这些测试覆盖单元测试无法验证的部分：
//! - 真实 socket 的 MTU 行为
//! - 多帧连续发送时的序号与缓冲状态
//! - 模拟丢包下 FEC 的实际恢复效果

use std::time::{Duration, Instant};

use linkcast_transport::packet::MediaKind;
use linkcast_transport::receiver::MediaReceiver;
use linkcast_transport::sender::MediaSender;

/// 构造一段有辨识度的测试数据。
fn make_payload(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

/// 通过真实 UDP 回环发送。
#[tokio::test]
async fn udp_loopback_single_frame() {
    let rx_socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let tx_socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let rx_addr = rx_socket.local_addr().unwrap();
    tx_socket.connect(rx_addr).await.unwrap();

    let payload = make_payload(5_000, 7);
    let mut sender = MediaSender::new();
    let dg = sender.prepare_frame(MediaKind::Video, 1000, true, &payload);
    assert!(dg.len() > 1, "5KB 应被切分成多片");

    for d in &dg {
        tx_socket.send(d).await.unwrap();
    }

    let mut rx = MediaReceiver::new();
    let mut buf = [0u8; 2048];
    let deadline = Instant::now() + Duration::from_secs(2);

    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(100), rx_socket.recv(&mut buf)).await {
            Ok(Ok(n)) => rx.on_datagram(&buf[..n], 1000),
            Ok(Err(e)) => panic!("recv 失败: {e}"),
            Err(_) => break,
        }
    }

    // 推进抖动缓冲
    let mut got = Vec::new();
    for t in 0..300u64 {
        rx.tick(1000, false);
        if let Some(f) = rx.poll(1000 + t) {
            got.push(f);
        }
    }

    assert_eq!(got.len(), 1, "应收到完整一帧");
    assert_eq!(got[0].payload, payload, "数据必须逐字节一致");
}

#[tokio::test]
async fn udp_loopback_with_simulated_loss_and_fec() {
    let rx_socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let tx_socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let rx_addr = rx_socket.local_addr().unwrap();
    tx_socket.connect(rx_addr).await.unwrap();

    let payload = make_payload(20_000, 11);
    let mut sender = MediaSender::new();
    let dg = sender.prepare_frame(MediaKind::Video, 2000, true, &payload);

    // 每隔 5 片丢 1 片（模拟 20% 的丢包，远超真实网络）
    let mut dropped = 0;
    for (i, d) in dg.iter().enumerate() {
        if i % 5 == 2 {
            dropped += 1;
            continue;
        }
        tx_socket.send(d).await.unwrap();
    }
    assert!(dropped > 0, "测试前提：确实丢了包");

    let mut rx = MediaReceiver::new();
    let mut buf = [0u8; 2048];
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(100), rx_socket.recv(&mut buf)).await {
            Ok(Ok(n)) => rx.on_datagram(&buf[..n], 2000),
            Ok(Err(_)) => break,
            Err(_) => break,
        }
    }

    // 触发 FEC 恢复
    rx.tick(2000, true);

    let mut got = Vec::new();
    for t in 0..300u64 {
        rx.tick(2000, false);
        if let Some(f) = rx.poll(2000 + t) {
            got.push(f);
        }
    }

    // 20% 随机丢包下，FEC 无法恢复所有组，但必须能恢复一部分
    assert!(rx.stats().fec_recovered > 0, "FEC 应当恢复了一些分片");
    if let Some(frame) = got.first() {
        assert_eq!(frame.payload.len(), payload.len());
    }
}

#[tokio::test]
async fn multiple_frames_sequential() {
    let rx_socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let tx_socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let rx_addr = rx_socket.local_addr().unwrap();
    tx_socket.connect(rx_addr).await.unwrap();

    let mut sender = MediaSender::new();
    let mut rx = MediaReceiver::new();
    let mut buf = [0u8; 2048];
    let mut payloads = Vec::new();

    for i in 0..10u8 {
        let p = make_payload(800 + i as usize * 100, i);
        payloads.push(p.clone());
        let dg = sender.prepare_frame(MediaKind::Video, 3000 + i as u32 * 33, i == 0, &p);
        for d in &dg {
            tx_socket.send(d).await.unwrap();
        }

        // 立即收完这一帧的包
        let deadline = Instant::now() + Duration::from_millis(200);
        while Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(20), rx_socket.recv(&mut buf)).await {
                Ok(Ok(n)) => rx.on_datagram(&buf[..n], 3000 + i as u64 * 33),
                _ => break,
            }
        }
    }

    rx.tick(4000, false);
    let mut got = Vec::new();
    for t in 0..400u64 {
        rx.tick(4000, false);
        if let Some(f) = rx.poll(4000 + t) {
            got.push(f);
        }
    }

    assert_eq!(got.len(), 10, "10 帧应全部收到");
    for (i, f) in got.iter().enumerate() {
        assert_eq!(f.payload, payloads[i], "第 {i} 帧内容必须一致");
    }
    assert_eq!(rx.stats().frames_lost, 0, "连续发送不应被判定为丢帧");
}

#[tokio::test]
async fn datagram_size_within_mtu_safety() {
    // 关键安全性：任何 datagram 都不能超过 MAX_PAYLOAD，
    // 否则真实网络会分片，一丢则整包作废。
    let mut sender = MediaSender::new();
    for size in [1usize, 100, 1184, 1185, 50_000, 200_000] {
        let dg = sender.prepare_frame(MediaKind::Video, 0, true, &vec![0u8; size]);
        for d in &dg {
            assert!(
                d.len() <= linkcast_transport::MAX_PAYLOAD,
                "size={size} 产生了 {} 字节的 datagram，超过 MTU 安全上限",
                d.len()
            );
        }
    }
}
