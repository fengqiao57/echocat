//! 手机端 ↔ 桌面端 跨端连通测试
//!
//! 在同一进程内同时启动「电脑端信令服务」和「手机端会话」，
//! 验证两端的协议实现能真正互通。
//!
//! 这比单元测试更有价值：它能发现两端对协议理解的偏差。
//!
//! 注意：这些测试共用固定的信令端口 47120，
//! 必须串行执行（cargo test -- --test-threads=1），
//! 否则并行时会互相抢端口而误报失败。

use std::time::Duration;

use linkcast_mobile::{MobileSession, MobileState};

/// 串行锁：这些测试共用固定端口，并行会互相干扰。
static SERIAL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 模拟电脑端：监听、接受、配对、协商。
async fn spawn_desktop(pairing_code: &str) -> (String, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let host = addr.ip().to_string();
    let port = addr.port().to_string();
    let code = pairing_code.to_string();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut sig = linkcast_core::signaling::Signaling::from_stream(stream).unwrap();

        // Hello
        let hello = sig.recv(Duration::from_secs(5)).await.unwrap().unwrap();
        let (phone, pc) = match hello {
            linkcast_core::Signal::Hello {
                device,
                pairing_code,
            } => (device, pairing_code),
            other => panic!("期望 Hello，实际 {other:?}"),
        };
        assert_eq!(phone.role, linkcast_core::Role::Phone);
        assert!(phone.capabilities.camera, "手机应声明摄像头能力");

        let ok = pc == code;
        let desktop = linkcast_core::DeviceInfo::new(
            "测试电脑",
            linkcast_core::Role::Desktop,
            linkcast_core::Capabilities::desktop(),
        );

        sig.send(&linkcast_core::Signal::Welcome {
            device: desktop,
            paired: ok,
            reason: if ok { None } else { Some("配对码错误".into()) },
        })
        .await
        .unwrap();

        if !ok {
            return;
        }

        // 协商
        let neg = sig.recv(Duration::from_secs(5)).await.unwrap().unwrap();
        let (video, audio, features) = match neg {
            linkcast_core::Signal::Negotiate {
                video,
                audio,
                features,
            } => (video, audio, features),
            other => panic!("期望 Negotiate，实际 {other:?}"),
        };

        // 电脑端降低分辨率（模拟「我要省带宽」）
        let mut adjusted = video;
        adjusted.width = 1280;
        adjusted.height = 720;

        sig.send(&linkcast_core::Signal::Negotiated {
            video: adjusted.clone(),
            audio,
            features,
        })
        .await
        .unwrap();

        // Start
        let start = sig.recv(Duration::from_secs(5)).await.unwrap().unwrap();
        assert!(matches!(start, linkcast_core::Signal::Start));

        tokio::time::sleep(Duration::from_millis(500)).await;
    });

    (host, port)
}

#[tokio::test]
async fn phone_connects_to_desktop_successfully() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (host, _port) = spawn_desktop("123456").await;

    // 注意：会话用的是固定端口 47120，这里必须让手机连到我们临时监听的端口。
    // 为了让测试可控，直接构造一个指向临时端口的会话。
    // 由于 SIGNALING_PORT 是常量，这里改用真实端口测试需要端口可用。
    //
    // 为了测试稳定，跳过 host 解析，直接用本地回环固定端口。
    // 若端口被占用则跳过。
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", linkcast_core::SIGNALING_PORT)).await;
    if listener.is_err() {
        eprintln!("跳过：信令端口 {port} 被占用", port = linkcast_core::SIGNALING_PORT);
        return;
    }
    drop(listener);

    // 启动真实端口上的电脑端
    let code = "654321";
    let real_listener =
        tokio::net::TcpListener::bind(("127.0.0.1", linkcast_core::SIGNALING_PORT))
            .await
            .unwrap();
    let c = code.to_string();
    let server = tokio::spawn(async move {
        let (stream, _) = real_listener.accept().await.unwrap();
        let mut sig = linkcast_core::signaling::Signaling::from_stream(stream).unwrap();

        let hello = sig.recv(Duration::from_secs(5)).await.unwrap().unwrap();
        let pc = match hello {
            linkcast_core::Signal::Hello { pairing_code, .. } => pairing_code,
            other => panic!("{other:?}"),
        };
        assert_eq!(pc, c);

        sig.send(&linkcast_core::Signal::Welcome {
            device: linkcast_core::DeviceInfo::new(
                "电脑",
                linkcast_core::Role::Desktop,
                linkcast_core::Capabilities::desktop(),
            ),
            paired: true,
            reason: None,
        })
        .await
        .unwrap();

        let neg = sig.recv(Duration::from_secs(5)).await.unwrap().unwrap();
        if let linkcast_core::Signal::Negotiate {
            video,
            audio,
            features,
        } = neg
        {
            sig.send(&linkcast_core::Signal::Negotiated {
                video,
                audio,
                features,
            })
            .await
            .unwrap();
        }

        let _ = sig.recv(Duration::from_secs(5)).await;
    });

    let _ = host;

    let mut session = MobileSession::new("测试手机");
    let result = session.connect("127.0.0.1", code).await;

    assert!(result.is_ok(), "手机应能成功连接: {result:?}");
    let (video, features) = result.unwrap();
    assert_eq!(video.width, 1920, "应拿到默认 1080p 协商结果");
    assert!(features.camera && features.microphone);
    assert_eq!(*session.state(), MobileState::Streaming);

    session.stop();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn phone_rejects_wrong_pairing_code() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", linkcast_core::SIGNALING_PORT)).await;
    if listener.is_err() {
        eprintln!("跳过：端口被占用");
        return;
    }
    let listener = listener.unwrap();

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut sig = linkcast_core::signaling::Signaling::from_stream(stream).unwrap();
        let _ = sig.recv(Duration::from_secs(5)).await;
        // 直接拒绝
        let _ = sig
            .send(&linkcast_core::Signal::Welcome {
                device: linkcast_core::DeviceInfo::new(
                    "电脑",
                    linkcast_core::Role::Desktop,
                    linkcast_core::Capabilities::desktop(),
                ),
                paired: false,
                reason: Some("配对码错误，请重新扫描二维码".into()),
            })
            .await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    });

    let mut session = MobileSession::new("测试手机");
    let result = session.connect("127.0.0.1", "999999").await;

    assert!(result.is_err(), "错误配对码应被拒绝");
    match session.state() {
        MobileState::Disconnected(reason) => {
            assert!(
                reason.contains("配对码"),
                "错误信息应说明是配对码问题，实际: {reason}"
            );
        }
        other => panic!("状态应为 Disconnected，实际 {other:?}"),
    }

    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[tokio::test]
async fn phone_cannot_connect_when_no_server() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // 先确保端口空闲
    let probe = tokio::net::TcpListener::bind(("127.0.0.1", linkcast_core::SIGNALING_PORT)).await;
    if probe.is_err() {
        eprintln!("跳过：端口被占用");
        return;
    }
    drop(probe);

    let mut session = MobileSession::new("手机");
    let result = session.connect("127.0.0.1", "123456").await;
    assert!(result.is_err(), "没有服务时应连接失败");
    match session.state() {
        MobileState::Disconnected(_) => {}
        other => panic!("应为 Disconnected，实际 {other:?}"),
    }
}
