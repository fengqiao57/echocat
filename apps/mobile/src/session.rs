//! 手机端会话
//!
//! 负责与电脑端建立连接、协商参数、推送媒体。
//!
//! # 方向
//!
//! 手机是主动方：
//! - 发起 TCP 信令连接（电脑在监听）
//! - 主动推送 UDP 媒体流
//! - 接收电脑发来的扬声器音频
//!
//! # 与桌面端 session 的差异
//!
//! 桌面端的 session 是「被叫」，负责监听和接受；
//! 手机端的 session 是「主叫」，负责连接和推流。
//! 握手流程相同，只是角色互换。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;

use linkcast_core::protocol::{
    AudioProfile, Capabilities, DeviceInfo, FeatureSet, Role, Signal, VideoProfile,
    SIGNALING_PORT,
};
use linkcast_core::signaling::Signaling;
use linkcast_transport::packet::MediaKind;
use linkcast_transport::sender::MediaSender;

/// 手机端会话状态。
#[derive(Debug, Clone, PartialEq)]
pub enum MobileState {
    /// 未连接
    Idle,
    /// 正在连接电脑
    Connecting,
    /// 等待配对（输入配对码）
    Pairing,
    /// 已连接，正在推流
    Streaming,
    /// 已断开
    Disconnected(String),
}

/// 手机端会话统计。
#[derive(Debug, Clone, Copy, Default)]
pub struct MobileStats {
    pub video_frames_sent: u64,
    pub audio_frames_sent: u64,
    pub bytes_sent: u64,
    pub fragments_sent: u64,
    pub frames_dropped: u64,
}

/// 手机端会话。
pub struct MobileSession {
    device: DeviceInfo,
    state: MobileState,
    control: Arc<AtomicBool>,
    stats: Arc<SessionCounters>,
    /// 目标电脑地址
    peer: Option<String>,
}

#[derive(Default)]
struct SessionCounters {
    video_frames: AtomicU64,
    audio_frames: AtomicU64,
    bytes: AtomicU64,
    fragments: AtomicU64,
    dropped: AtomicU64,
}

impl MobileSession {
    /// 创建会话。
    pub fn new(device_name: impl Into<String>) -> Self {
        Self {
            device: DeviceInfo::new(device_name, Role::Phone, Capabilities::phone()),
            state: MobileState::Idle,
            control: Arc::new(AtomicBool::new(false)),
            stats: Arc::new(SessionCounters::default()),
            peer: None,
        }
    }

    pub fn device(&self) -> &DeviceInfo {
        &self.device
    }

    pub fn state(&self) -> &MobileState {
        &self.state
    }

    pub fn stats(&self) -> MobileStats {
        MobileStats {
            video_frames_sent: self.stats.video_frames.load(Ordering::Relaxed),
            audio_frames_sent: self.stats.audio_frames.load(Ordering::Relaxed),
            bytes_sent: self.stats.bytes.load(Ordering::Relaxed),
            fragments_sent: self.stats.fragments.load(Ordering::Relaxed),
            frames_dropped: self.stats.dropped.load(Ordering::Relaxed),
        }
    }

    /// 连接到电脑并完成握手。
    ///
    /// 返回协商出的视频参数，供 Kotlin 侧配置编码器。
    pub async fn connect(
        &mut self,
        host: &str,
        pairing_code: &str,
    ) -> Result<(VideoProfile, FeatureSet)> {
        self.state = MobileState::Connecting;
        let addr = format!("{host}:{SIGNALING_PORT}");

        let stream = match tokio::net::TcpStream::connect(&addr).await {
            Ok(s) => s,
            Err(e) => {
                self.state = MobileState::Disconnected(format!("连接失败: {e}"));
                return Err(e.into());
            }
        };

        let mut sig = Signaling::from_stream(stream)?;
        self.peer = Some(host.to_string());

        // Hello
        sig.send(&Signal::Hello {
            device: self.device.clone(),
            pairing_code: pairing_code.to_string(),
        })
        .await?;

        // Welcome
        let welcome = sig
            .recv(Duration::from_secs(5))
            .await?
            .ok_or_else(|| anyhow::anyhow!("等待响应超时，请检查配对码"))?;

        match welcome {
            Signal::Welcome { paired, reason, .. } => {
                if !paired {
                    let msg = reason.unwrap_or_else(|| "配对失败".into());
                    self.state = MobileState::Disconnected(msg.clone());
                    anyhow::bail!("{msg}");
                }
            }
            Signal::Error { message, .. } => {
                self.state = MobileState::Disconnected(message.clone());
                anyhow::bail!("{message}");
            }
            other => {
                self.state = MobileState::Disconnected("协议错误".into());
                anyhow::bail!("未预期的响应: {other:?}");
            }
        }

        // 协商
        let video = VideoProfile::default();
        let features = FeatureSet::all();
        sig.send(&Signal::Negotiate {
            video: video.clone(),
            audio: AudioProfile::default(),
            features: features.clone(),
        })
        .await?;

        let negotiated = sig
            .recv(Duration::from_secs(5))
            .await?
            .ok_or_else(|| anyhow::anyhow!("协商超时"))?;

        let (final_video, final_features) = match negotiated {
            Signal::Negotiated { video, features, .. } => (video, features),
            Signal::Error { message, .. } => anyhow::bail!("{message}"),
            other => anyhow::bail!("未预期的协商响应: {other:?}"),
        };

        sig.send(&Signal::Start).await?;

        self.control.store(true, Ordering::Relaxed);
        self.state = MobileState::Streaming;

        // 释放信令连接：媒体走 UDP，信令仅用于心跳时可以放到后台
        // （当前版本先不维持信令，媒体流独立工作）
        let _ = sig.close().await;

        Ok((final_video, final_features))
    }

    /// 推送一帧编码后的视频数据。
    ///
    /// `data` 是 H.264 Annex-B 数据（含 SPS/PPS 的关键帧）。
    pub fn push_video(&mut self, sender: &mut MediaSender, data: &[u8], is_keyframe: bool, ts_ms: u32) -> usize {
        if !self.control.load(Ordering::Relaxed) {
            return 0;
        }

        let dg = sender.prepare_frame(MediaKind::Video, ts_ms, is_keyframe, data);
        let n = dg.len();
        self.stats.video_frames.fetch_add(1, Ordering::Relaxed);
        self.stats.fragments.fetch_add(n as u64, Ordering::Relaxed);
        n
    }

    /// 推送一个音频包。
    pub fn push_audio(&mut self, sender: &mut MediaSender, data: &[u8], ts_ms: u32) -> usize {
        if !self.control.load(Ordering::Relaxed) {
            return 0;
        }

        let dg = sender.prepare_frame(MediaKind::MicUp, ts_ms, false, data);
        let n = dg.len();
        self.stats.audio_frames.fetch_add(1, Ordering::Relaxed);
        self.stats.fragments.fetch_add(n as u64, Ordering::Relaxed);
        n
    }

    /// 记录发送字节（由调用方在 sendto 成功后调用）。
    pub fn record_bytes(&self, n: usize) {
        self.stats.bytes.fetch_add(n as u64, Ordering::Relaxed);
    }

    /// 停止推流。
    pub fn stop(&mut self) {
        self.control.store(false, Ordering::Relaxed);
        self.state = MobileState::Idle;
    }

    pub fn is_running(&self) -> bool {
        self.control.load(Ordering::Relaxed)
    }

    pub fn peer(&self) -> Option<&str> {
        self.peer.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_session_is_idle() {
        let s = MobileSession::new("测试手机");
        assert_eq!(*s.state(), MobileState::Idle);
        assert!(!s.is_running());
        assert_eq!(s.device().role, Role::Phone);
    }

    #[test]
    fn device_has_all_capabilities() {
        let s = MobileSession::new("手机");
        let caps = &s.device().capabilities;
        assert!(caps.camera, "手机应能提供摄像头");
        assert!(caps.microphone, "手机应能提供麦克风");
        assert!(caps.speaker, "手机应能播放声音");
        assert!(!caps.system_audio, "手机没有系统音频回环");
    }

    #[test]
    fn push_when_stopped_does_nothing() {
        let mut s = MobileSession::new("手机");
        let mut sender = MediaSender::new();
        let n = s.push_video(&mut sender, &[0u8; 100], true, 0);
        assert_eq!(n, 0, "未启动时不应产生分片");
        assert_eq!(s.stats().video_frames_sent, 0);
    }

    #[test]
    fn push_when_running_counts() {
        let mut s = MobileSession::new("手机");
        s.control.store(true, Ordering::Relaxed);
        let mut sender = MediaSender::new();

        s.push_video(&mut sender, &[0u8; 100], true, 0);
        assert_eq!(s.stats().video_frames_sent, 1);
        assert!(s.stats().fragments_sent >= 1);

        s.push_audio(&mut sender, &[0u8; 40], 0);
        assert_eq!(s.stats().audio_frames_sent, 1);
    }

    #[test]
    fn stop_resets_state() {
        let mut s = MobileSession::new("手机");
        s.control.store(true, Ordering::Relaxed);
        assert!(s.is_running());
        s.stop();
        assert!(!s.is_running());
        assert_eq!(*s.state(), MobileState::Idle);
    }

    #[test]
    fn bytes_recorded() {
        let s = MobileSession::new("手机");
        s.record_bytes(1024);
        s.record_bytes(2048);
        assert_eq!(s.stats().bytes_sent, 3072);
    }

    #[test]
    fn connect_to_unreachable_fails_gracefully() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mut s = MobileSession::new("手机");
            // 连一个肯定没有服务的端口
            let r = s.connect("127.0.0.1", "000000").await;
            assert!(r.is_err(), "连不上应返回错误而非 panic");
            match s.state() {
                MobileState::Disconnected(_) => {}
                other => panic!("失败后状态应为 Disconnected，实际 {other:?}"),
            }
        });
    }
}
