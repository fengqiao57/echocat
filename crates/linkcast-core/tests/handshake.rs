//! 端到端集成测试：模拟手机端连接电脑端完成完整握手
//!
//! 这些测试不依赖 Tauri UI，只验证协议、信令与状态机是否正确。

use std::time::Duration;

use linkcast_core::protocol::{
    AudioProfile, Capabilities, DeviceInfo, FeatureSet, Role, Signal, VideoProfile, SIGNALING_PORT,
};
use linkcast_core::signaling::{verify_pairing, PairingResult, Signaling};
use tokio::net::TcpListener;

/// 模拟「电脑端」：监听、接受、校验配对码、回 Welcome。
async fn spawn_fake_desktop(expected_code: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut sig = Signaling::from_stream(stream).unwrap();

        let hello = sig.recv(Duration::from_secs(5)).await.unwrap().unwrap();
        let (peer, code) = match hello {
            Signal::Hello { device, pairing_code } => (device, pairing_code),
            other => panic!("期望 Hello，实际 {other:?}"),
        };
        assert_eq!(peer.role, Role::Phone);

        let ok = verify_pairing(&code, &expected_code) == PairingResult::Paired;
        let desktop = DeviceInfo::new("测试电脑", Role::Desktop, Capabilities::desktop());

        sig.send(&Signal::Welcome {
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
            Signal::Negotiate { video, audio, features } => (video, audio, features),
            other => panic!("期望 Negotiate，实际 {other:?}"),
        };

        sig.send(&Signal::Negotiated { video, audio, features })
            .await
            .unwrap();

        // 等 Start
        let start = sig.recv(Duration::from_secs(5)).await.unwrap().unwrap();
        assert!(matches!(start, Signal::Start));

        // 回一条统计
        sig.send(&Signal::Stats {
            latency_ms: 38,
            bitrate: 4_000_000,
            fps: 30,
            dropped_frames: 2,
            thermal_level: 0,
        })
        .await
        .unwrap();

        tokio::time::sleep(Duration::from_millis(200)).await;
    });

    addr
}

/// 完整握手：正确配对码应当走通全部阶段。
#[tokio::test]
async fn full_handshake_succeeds_with_correct_code() {
    let code = "123456".to_string();
    let addr = spawn_fake_desktop(code.clone()).await;

    let mut sig = linkcast_core::signaling::connect(addr.as_str()).await.unwrap();

    // 1. Hello
    let phone = DeviceInfo::new("测试手机", Role::Phone, Capabilities::phone());
    sig.send(&Signal::Hello {
        device: phone,
        pairing_code: code.clone(),
    })
    .await
    .unwrap();

    // 2. Welcome
    let welcome = sig.recv(Duration::from_secs(5)).await.unwrap().unwrap();
    match welcome {
        Signal::Welcome { paired, device, .. } => {
            assert!(paired, "应当配对成功");
            assert_eq!(device.role, Role::Desktop);
            assert!(device.capabilities.system_audio);
        }
        other => panic!("期望 Welcome，实际 {other:?}"),
    }

    // 3. 协商
    sig.send(&Signal::Negotiate {
        video: VideoProfile::default(),
        audio: AudioProfile::default(),
        features: FeatureSet::all(),
    })
    .await
    .unwrap();

    let negotiated = sig.recv(Duration::from_secs(5)).await.unwrap().unwrap();
    match negotiated {
        Signal::Negotiated { video, features, .. } => {
            assert_eq!(video.width, 1920);
            assert_eq!(video.fps, 30);
            assert!(features.camera && features.microphone && features.speaker);
        }
        other => panic!("期望 Negotiated，实际 {other:?}"),
    }

    // 4. Start
    sig.send(&Signal::Start).await.unwrap();

    // 5. 收到统计
    let stats = sig.recv(Duration::from_secs(5)).await.unwrap().unwrap();
    match stats {
        Signal::Stats { latency_ms, fps, .. } => {
            assert_eq!(latency_ms, 38);
            assert_eq!(fps, 30);
        }
        other => panic!("期望 Stats，实际 {other:?}"),
    }

    assert!(SIGNALING_PORT > 0);
}

/// 错误配对码应当被拒绝。
#[tokio::test]
async fn wrong_code_is_rejected() {
    let addr = spawn_fake_desktop("111111".to_string()).await;

    let mut sig = linkcast_core::signaling::connect(addr.as_str()).await.unwrap();
    let phone = DeviceInfo::new("测试手机", Role::Phone, Capabilities::phone());

    sig.send(&Signal::Hello {
        device: phone,
        pairing_code: "999999".into(), // 故意错
    })
    .await
    .unwrap();

    let welcome = sig.recv(Duration::from_secs(5)).await.unwrap().unwrap();
    match welcome {
        Signal::Welcome { paired, reason, .. } => {
            assert!(!paired, "错误配对码不应配对成功");
            assert!(reason.is_some());
        }
        other => panic!("期望 Welcome，实际 {other:?}"),
    }
}

/// 协议版本不兼容必须被识别。
#[test]
fn incompatible_version_detected() {
    let mut dev = DeviceInfo::new("旧版手机", Role::Phone, Capabilities::phone());
    dev.protocol_version = 0;
    assert!(linkcast_core::signaling::check_version(&dev).is_err());
}

/// 配对 URI 往返一致（扫码链路）。
#[test]
fn pairing_uri_roundtrip_with_chinese_name() {
    let name = "小明 的小米 14 Ultra";
    let uri = format!(
        "linkcast://connect?host=192.168.1.23&port=47120&code=482913&name={}",
        url_escape(name)
    );

    let parsed = parse_uri(&uri).expect("应当能解析");
    assert_eq!(parsed.0, "192.168.1.23");
    assert_eq!(parsed.1, 47120);
    assert_eq!(parsed.2, "482913");
    assert_eq!(parsed.3, name);
}

// 测试辅助：与 desktop 端 qr.rs 相同的编码规则
fn url_escape(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "%20".to_string(),
            o => format!("%{o:02X}"),
        })
        .collect()
}

fn parse_uri(uri: &str) -> Option<(String, u16, String, String)> {
    let rest = uri.strip_prefix("linkcast://connect?")?;
    let mut host = None;
    let mut port = 0;
    let mut code = String::new();
    let mut name = String::new();
    for pair in rest.split('&') {
        let (k, v) = pair.split_once('=')?;
        match k {
            "host" => host = Some(v.to_string()),
            "port" => port = v.parse().ok()?,
            "code" => code = v.to_string(),
            "name" => name = v.to_string(),
            _ => {}
        }
    }
    Some((host?, port, code, url_unescape(&name)))
}

fn url_unescape(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}
