//! LinkCast Android 采集端
//!
//! # 职责
//!
//! 手机是**采集方**：
//! 1. 采集摄像头（CameraX / MediaCodec 硬件编码）
//! 2. 采集麦克风（AAudio 低延迟）
//! 3. 播放电脑传来的声音（需求 A/B）
//! 4. 通过 UDP 把音视频推给电脑
//!
//! # 与桌面端的关系
//!
//! | 组件 | 是否共享 |
//! |---|---|
//! | `linkcast-core`（协议、发现、信令） | ✅ 同一份代码 |
//! | `linkcast-transport`（分片、FEC、抖动缓冲） | ✅ 同一份代码 |
//! | `linkcast-codec`（H.264 分帧、SPS 解析） | ✅ 同一份代码 |
//! | 采集/编码 | ❌ 平台相关（Kotlin） |
//! | UI | ❌ 移动端布局独立 |
//!
//! 共享这三层意味着两端**不可能出现协议不一致**。
//!
//! # 平台能力边界
//!
//! Rust 侧负责：网络、分片、协议、抖动缓冲
//! Kotlin 侧负责：采集、编码、播放、权限、前台服务
//!
//! 两者通过 JNI 交换压缩后的数据（而不是原始帧），
//! 避免跨语言拷贝大量像素。

pub mod commands;
pub mod connect;
pub mod session;

#[cfg(target_os = "android")]
pub mod android_log;
#[cfg(target_os = "android")]
pub mod jni_bridge;
#[cfg(target_os = "android")]
pub mod jni_callback;
pub mod reverse;

pub use session::{MobileSession, MobileState, MobileStats};
