//! LinkCast 核心库
//!
//! 共享给 Windows 端与 Android 端的纯 Rust 逻辑：
//! 协议定义、设备发现、信令、延迟自适应。
//!
//! 这里**不包含**任何平台相关的音视频采集/编码代码，
//! 那些属于各平台的 `media` 层。

pub mod discovery;
pub mod latency;
pub mod protocol;
pub mod signaling;
pub mod sync;

pub use sync::{AudioClock, AvSync, SyncAction, SyncStats, TimestampAligner};
pub use protocol::{
    AudioProfile, Capabilities, DeviceInfo, FeatureSet, Role, Signal, VideoProfile,
    PROTOCOL_VERSION, SIGNALING_PORT,
};

/// 应用名，用于日志与窗口标题。
pub const APP_NAME: &str = "EchoCat";

/// 应用版本。
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
