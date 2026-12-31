//! LinkCast 通信协议定义
//!
//! 设计目标：
//! - 局域网内低延迟
//! - 协议轻量（信令走 TCP/JSON，媒体走 WebRTC/UDP）
//! - 可扩展（未来加设备、加能力不影响老客户端）

use serde::{Deserialize, Serialize};

/// 协议版本。主版本不兼容时拒绝连接。
pub const PROTOCOL_VERSION: u16 = 1;

/// 默认信令端口。
pub const SIGNALING_PORT: u16 = 47120;

/// mDNS 服务类型。
pub const MDNS_SERVICE: &str = "_linkcast._tcp.local.";

/// 设备能力位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Capabilities {
    /// 能提供摄像头画面（手机）
    pub camera: bool,
    /// 能提供麦克风输入（手机）
    pub microphone: bool,
    /// 能播放音频（手机：扬声器需求 A/B）
    pub speaker: bool,
    /// 能采集系统音频回环（电脑）
    pub system_audio: bool,
}

impl Capabilities {
    /// 手机采集端默认能力
    pub fn phone() -> Self {
        Self {
            camera: true,
            microphone: true,
            speaker: true,
            system_audio: false,
        }
    }

    /// 电脑接收端默认能力
    pub fn desktop() -> Self {
        Self {
            camera: false,
            microphone: false,
            speaker: false,
            system_audio: true,
        }
    }
}

/// 设备角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// 手机：采集方
    Phone,
    /// 电脑：接收方
    Desktop,
}

/// 设备描述。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// 设备唯一 ID（持久化）
    pub id: String,
    /// 便于用户识别的名称，如「小明的小米 14」
    pub name: String,
    pub role: Role,
    pub capabilities: Capabilities,
    /// 平台标识：android / windows
    pub platform: String,
    /// 应用版本
    pub app_version: String,
    pub protocol_version: u16,
}

impl DeviceInfo {
    pub fn new(name: impl Into<String>, role: Role, capabilities: Capabilities) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.into(),
            role,
            capabilities,
            platform: std::env::consts::OS.to_string(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: PROTOCOL_VERSION,
        }
    }
}

/// 媒体流参数协商。
///
/// 所有参数都由「手机端能力」决定，电脑端只做接受或拒绝。
/// 目标是给出一条足够低延迟的配置组合。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoProfile {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// H.264 码率上限（bps）
    pub bitrate: u32,
    /// 画面顺时针旋转角度（0/90/180/270）。
    ///
    /// 手机摄像头（尤其是 CameraX 直连 MediaCodec Surface）输出的是
    /// 传感器原始方向的缓冲区，需要由接收端按此角度顺时针旋转后才能正立。
    /// 老客户端没有该字段时按 0 处理。
    #[serde(default)]
    pub rotation: u32,
    /// 旋转后是否沿竖直轴水平镜像（前置摄像头自拍画面通常为 true）
    #[serde(default)]
    pub mirror: bool,
}

impl Default for VideoProfile {
    fn default() -> Self {
        // 1080p30 是低延迟与清晰度的平衡点。
        // 注意：不追求 4K，4K 会显著抬高编码延迟与发热。
        Self {
            width: 1920,
            height: 1080,
            fps: 30,
            bitrate: 4_000_000,
            rotation: 0,
            mirror: false,
        }
    }
}

impl VideoProfile {
    /// 720p60 —— 动作场景优先流畅
    pub fn smooth() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 60,
            bitrate: 2_500_000,
            rotation: 0,
            mirror: false,
        }
    }

    /// 360p15 —— 手机过热时的保底档
    pub fn thermal_floor() -> Self {
        Self {
            width: 640,
            height: 360,
            fps: 15,
            bitrate: 500_000,
            rotation: 0,
            mirror: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioProfile {
    pub sample_rate: u32,
    pub channels: u8,
    /// Opus 帧长（毫秒）。10ms / 20ms 是低延迟甜点区。
    pub frame_ms: u32,
    pub bitrate: u32,
}

impl Default for AudioProfile {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 1,
            frame_ms: 20,
            bitrate: 64_000,
        }
    }
}

/// 用户想启用的功能组合。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct FeatureSet {
    pub camera: bool,
    pub microphone: bool,
    /// 电脑声音 → 手机（需求 A：戴耳机听；需求 B：会议室外放）
    pub speaker: bool,
}

impl FeatureSet {
    pub fn all() -> Self {
        Self {
            camera: true,
            microphone: true,
            speaker: true,
        }
    }
}

/// 信令消息（走 TCP，JSON 编码）。
///
/// 媒体本身不经过这里——这里只负责「谈好怎么传」。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Signal {
    /// 客户端问候，携带设备信息
    Hello {
        device: DeviceInfo,
        /// 配对码（用户输入或扫码得到），空表示未配对
        pairing_code: String,
    },
    /// 【PC → 手机】请求连接手机
    ///
    /// # 为什么需要这个
    ///
    /// 原架构只有「手机主动连 PC」。但用户期望的是：
    /// PC 在「附近设备」里看到手机后**点击就能连**，
    /// 手机端弹窗确认配对码，用户点「允许」后建立连接。
    ///
    /// 这需要三条新消息：
    /// 1. `ConnectRequest`（PC → 手机）：我要连你
    /// 2. `ConnectAccepted`（手机 → PC）：用户同意了
    /// 3. `ConnectRejected`（手机 → PC）：用户拒绝
    ConnectRequest {
        /// 发起连接的 PC 设备信息
        device: DeviceInfo,
        /// 本次连接的配对码。
        ///
        /// # 为什么必须带
        ///
        /// 手机端在「PC 主动连接」这条路径上原本不知道配对码 ——
        /// 它只在手机主动连 PC 时才由用户输入/扫码得到。
        /// 若这里不传，手机回连时只能发空码，PC 端校验必然失败。
        ///
        /// 带上之后手机可以：
        /// 1. 在确认框里显示这个码，让用户核对
        /// 2. 用同一个码回连 PC，两端自然一致
        pairing_code: String,
    },
    /// 【手机 → PC】用户同意连接
    ConnectAccepted {
        /// 手机设备信息（后续协商要用）
        device: DeviceInfo,
    },
    /// 【手机 → PC】用户拒绝连接
    ConnectRejected { reason: String },
    /// 服务端接受
    Welcome {
        device: DeviceInfo,
        /// 是否配对成功
        paired: bool,
        /// 配对失败原因
        reason: Option<String>,
    },
    /// 协商媒体参数
    Negotiate { video: VideoProfile, audio: AudioProfile, features: FeatureSet },
    /// 协商结果
    Negotiated { video: VideoProfile, audio: AudioProfile, features: FeatureSet },
    /// WebRTC SDP offer / answer
    Sdp { sdp_type: String, sdp: String },
    /// WebRTC ICE 候选
    Ice { candidate: String, sdp_mid: Option<String>, sdp_mline_index: Option<u32> },
    /// 媒体流开始传输
    Start,
    /// 暂停（用户主动关摄像头等）
    Pause,
    /// 恢复
    Resume,
    /// 运行时统计（用于 UI 展示延迟、丢包、温度降级）
    Stats { latency_ms: u32, bitrate: u32, fps: u32, dropped_frames: u64, thermal_level: u8 },
    /// 【手机 → PC】推流中画面方向变化（横竖屏旋转 / 切换前后摄像头）。
    ///
    /// `rotation` 为顺时针旋转角度（0/90/180/270），`mirror` 为旋转后是否水平镜像。
    /// 老版本 PC 不认识该变体，因此仅在两端都是新版时才会收到。
    VideoOrientation { rotation: u32, mirror: bool },
    /// 心跳
    Ping { ts: u64 },
    Pong { ts: u64 },
    /// 错误
    Error { code: String, message: String },
    /// 断开
    Bye { reason: String },
}

/// 生成 6 位配对码（数字，便于口头念、键盘敲）。
pub fn generate_pairing_code() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let n: u32 = rng.gen_range(100_000..1_000_000);
    n.to_string()
}

/// 校验配对码格式。
pub fn is_valid_pairing_code(code: &str) -> bool {
    code.len() == 6 && code.chars().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_code_is_six_digits() {
        for _ in 0..100 {
            let code = generate_pairing_code();
            assert!(is_valid_pairing_code(&code), "invalid code: {code}");
        }
    }

    #[test]
    fn rejects_bad_codes() {
        assert!(!is_valid_pairing_code("12345"));
        assert!(!is_valid_pairing_code("1234567"));
        assert!(!is_valid_pairing_code("abcdef"));
        assert!(!is_valid_pairing_code(""));
    }

    #[test]
    fn capability_defaults_match_roles() {
        let phone = Capabilities::phone();
        assert!(phone.camera && phone.microphone && phone.speaker);
        assert!(!phone.system_audio);

        let desktop = Capabilities::desktop();
        assert!(!desktop.camera && desktop.system_audio);
    }

    #[test]
    fn signal_roundtrip() {
        let sig = Signal::Hello {
            device: DeviceInfo::new("测试机", Role::Phone, Capabilities::phone()),
            pairing_code: "123456".into(),
        };
        let json = serde_json::to_string(&sig).unwrap();
        let back: Signal = serde_json::from_str(&json).unwrap();
        match back {
            Signal::Hello { pairing_code, .. } => assert_eq!(pairing_code, "123456"),
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn thermal_floor_is_lower_than_default() {
        let d = VideoProfile::default();
        let f = VideoProfile::thermal_floor();
        assert!(f.width < d.width && f.bitrate < d.bitrate);
    }

    #[test]
    fn old_video_profile_defaults_orientation_fields() {
        let json = r#"{"width":1920,"height":1080,"fps":30,"bitrate":4000000}"#;
        let p: VideoProfile = serde_json::from_str(json).unwrap();
        assert_eq!(p.rotation, 0);
        assert!(!p.mirror);
    }

    #[test]
    fn video_orientation_signal_roundtrip() {
        let sig = Signal::VideoOrientation { rotation: 90, mirror: true };
        let json = serde_json::to_string(&sig).unwrap();
        assert!(json.contains("video_orientation"), "{json}");
        let back: Signal = serde_json::from_str(&json).unwrap();
        match back {
            Signal::VideoOrientation { rotation, mirror } => {
                assert_eq!(rotation, 90);
                assert!(mirror);
            }
            _ => panic!("wrong variant"),
        }
    }
}
