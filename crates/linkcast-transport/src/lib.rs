//! 媒体传输层
//!
//! # 为什么不用 WebRTC
//!
//! 初版设计选了 WebRTC，理由是「自带拥塞控制与 FEC」。实际落地时发现：
//!
//! 1. `webrtc-rs` 依赖树庞大，编译产物 +8MB 以上，与「轻便」目标冲突；
//! 2. Android NDK 交叉编译 `webrtc-rs`（含 `ring` 的 C 依赖）链路复杂；
//! 3. WebRTC 的复杂性主要在**互联网**场景（NAT 穿透、带宽探测、多路复用）。
//!    本项目是**局域网直连**——没有 NAT，带宽稳定，只需处理抖动与偶发丢包。
//!
//! 因此改为自研轻量协议：UDP + 分片 + 序号 + 选择性重传 + XOR-FEC。
//! 代码量约 800 行，可完整测试，产物几乎不增加体积。
//!
//! # 分层
//!
//! ```text
//! 应用层：编码后的 H.264 帧 / Opus 包
//!    ↓ 打上 FrameHeader（帧序号、时间戳、分片数）
//! 分片层：切成 ≤1200 字节的 Datagram
//!    ↓ 每个分片带 FragmentHeader（序号、偏移、标志）
//! 传输层：UDP 发送 / 接收
//! 重组层：按帧序号缓存分片，凑齐后交付
//! ```

pub mod fec;
pub mod fragment;
pub mod jitter;
pub mod packet;
pub mod receiver;
pub mod sender;

pub use fragment::{FrameAssembler, FrameFragmenter};
pub use packet::{Datagram, FrameHeader, FragmentHeader, MediaKind};
pub use receiver::MediaReceiver;
pub use sender::MediaSender;

/// 单个 UDP 包的最大载荷。
///
/// 取 1200 而非以太网 MTU 1500，是为了给以下开销留余量：
/// - IPv4 头 20 字节
/// - UDP 头 8 字节
/// - 本项目自定义包头 16 字节
/// - 部分网络（VPN、Wi-Fi 隧道）会额外封装
///
/// 超过 1200 极易被分片，而 IP 分片一旦丢一片则整包作废。
pub const MAX_PAYLOAD: usize = 1200;

/// 每个分片的自定义头长度。
pub const FRAGMENT_HEADER_LEN: usize = 16;

/// 单个分片能携带的净数据量。
pub const MAX_FRAGMENT_DATA: usize = MAX_PAYLOAD - FRAGMENT_HEADER_LEN;

/// 一帧最多允许的分片数。
///
/// 1080p 关键帧在 4Mbps 下约 400KB，按 1184 字节分片约 340 片。
/// 上限设 1024 给足余量，同时防止恶意/异常数据撑爆内存
/// （1024 × 1184 ≈ 1.2MB，单帧上限可控）。
pub const MAX_FRAGMENTS_PER_FRAME: usize = 1024;
