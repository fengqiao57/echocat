//! 输出层：把收到的媒体写进系统虚拟设备
//!
//! 这一层是「手机变成电脑摄像头/麦克风」的最终落点。
//!
//! # 两个输出目标
//!
//! | 目标 | 实现 | 用户在哪里看到 |
//! |---|---|---|
//! | 视频 | OBS 虚拟摄像头共享内存 | 会议软件摄像头列表里的「OBS Virtual Camera」 |
//! | 音频 | VB-Cable 写入端 | 会议软件麦克风列表里的「CABLE Output」 |
//!
//! # 线程约束
//!
//! 两者都必须在**创建它们的同一线程**里使用。因此每个输出器
//! 都设计为「创建后由专用线程独占」，通过 channel 投喂数据。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::JoinHandle;


/// 输出状态。前端据此显示「摄像头已就绪 / 未就绪」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputStatus {
    /// 未启动
    Idle,
    /// 正在输出
    Active,
    /// 已停止
    Stopped,
    /// 不可用（缺少依赖或平台不支持）
    Unavailable,
}

/// 视频输出器。
pub struct VideoOutput {
    handle: Option<JoinHandle<()>>,
    running: Arc<AtomicBool>,
    /// 已写入帧数
    frames_written: Arc<AtomicU64>,
    width: u32,
    height: u32,
}

impl VideoOutput {
    pub fn frames_written(&self) -> u64 {
        self.frames_written.load(Ordering::Relaxed)
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for VideoOutput {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 启动视频输出线程。
///
/// `decoded_frames` 提供 NV12 帧的接收端。
/// 返回 None 表示不可用（未安装 OBS 或非 Windows）。
#[cfg(windows)]
pub fn start_video_output(
    width: u32,
    height: u32,
    fps: u32,
    rx: Receiver<linkcast_video::Nv12Frame>,
) -> Option<VideoOutput> {
    use linkcast_video::ObsVirtualCam;

    // 先检查是否已安装，避免线程起来才发现不可用
    if !linkcast_video::obs_camera_installed() {
        log::warn!("未检测到 OBS 虚拟摄像头，视频输出不可用");
        return None;
    }

    let (ready_tx, ready_rx) = sync_channel::<Result<(), String>>(1);
    let running = Arc::new(AtomicBool::new(true));
    let frames_written = Arc::new(AtomicU64::new(0));
    let r_running = running.clone();
    let r_frames = frames_written.clone();

    let handle = std::thread::Builder::new()
        .name("linkcast-video-out".into())
        .spawn(move || {
            let mut cam = match ObsVirtualCam::open(width as usize, height as usize, fps) {
                Ok(c) => {
                    let _ = ready_tx.send(Ok(()));
                    c
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e.to_string()));
                    return;
                }
            };

            while r_running.load(Ordering::Relaxed) {
                match rx.recv_timeout(std::time::Duration::from_millis(100)) {
                    Ok(mut frame) => {
                        // 只写最新一帧：如果 OBS/输出线程短暂落后，队列里可能压着旧帧，
                        // 全部跳过，避免把积压的旧画面写进虚拟摄像头（那等于稳定增加延迟）。
                        while let Ok(newer) = rx.try_recv() {
                            frame = newer;
                        }
                        if cam.write_frame(&frame) {
                            r_frames.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            cam.stop();
            log::info!("视频输出线程退出");
        })
        .ok()?;

    // 等线程报告初始化结果
    match ready_rx.recv_timeout(std::time::Duration::from_secs(3)) {
        Ok(Ok(())) => {
            log::info!("视频输出已启动：{width}x{height}@{fps}");
            Some(VideoOutput {
                handle: Some(handle),
                running,
                frames_written,
                width,
                height,
            })
        }
        Ok(Err(e)) => {
            log::error!("视频输出初始化失败: {e}");
            let _ = handle.join();
            None
        }
        Err(_) => {
            log::error!("视频输出初始化超时");
            running.store(false, Ordering::Relaxed);
            let _ = handle.join();
            None
        }
    }
}

#[cfg(not(windows))]
pub fn start_video_output(
    _width: u32,
    _height: u32,
    _fps: u32,
    _rx: Receiver<()>,
) -> Option<VideoOutput> {
    None
}

/// 音频输出器（写入虚拟声卡）。
pub struct AudioOutput {
    handle: Option<JoinHandle<()>>,
    running: Arc<AtomicBool>,
    chunks_written: Arc<AtomicU64>,
}

impl AudioOutput {
    pub fn chunks_written(&self) -> u64 {
        self.chunks_written.load(Ordering::Relaxed)
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 启动音频输出线程，把 PCM 写入指定的虚拟声卡。
#[cfg(windows)]
pub fn start_audio_output(
    device_id: String,
    rx: Receiver<Vec<u8>>,
) -> Option<AudioOutput> {
    use linkcast_audio::VirtualMicWriter;

    let (ready_tx, ready_rx) = sync_channel::<Result<(), String>>(1);
    let running = Arc::new(AtomicBool::new(true));
    let chunks = Arc::new(AtomicU64::new(0));
    let r_running = running.clone();
    let r_chunks = chunks.clone();

    let handle = std::thread::Builder::new()
        .name("linkcast-audio-out".into())
        .spawn(move || {
            let mut writer = match VirtualMicWriter::open_for_mic(&device_id) {
                Ok(w) => {
                    let _ = ready_tx.send(Ok(()));
                    w
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e.to_string()));
                    return;
                }
            };

            // 把手机麦克风 PCM 持续、匀速地喂给虚拟声卡：
            //
            // - 保持约 20ms 的目标填充：既不空（避免设备插静音造成爆音/断音，
            //   也保证回声参考与回环时间轴严格一一对应），又不积压（低延迟）。
            // - 没有手机数据时补静音：真实通话/会议中麦克风是连续流。
            // - rx 里积压超过 80ms 就丢最旧的整帧，宁可丢也不累积延迟。
            const TARGET_FILL_MS: usize = 20;
            const MAX_PENDING_MS: usize = 80;
            let sr = writer.format().sample_rate as usize;
            // 目标填充不超过设备共享缓冲容量（个别虚拟声卡缓冲较小）
            let target_frames = (sr * TARGET_FILL_MS / 1000).min(writer.capacity_frames());
            let max_pending_bytes = sr * 2 * MAX_PENDING_MS / 1000;
            let mut pending: Vec<u8> = Vec::new();

            while r_running.load(Ordering::Relaxed) {
                // 1. 把网络层新到的 PCM 全部收进待写队列
                loop {
                    match rx.try_recv() {
                        Ok(data) => {
                            pending.extend_from_slice(&data);
                            if pending.len() > max_pending_bytes {
                                let mut drop_bytes = pending.len() - max_pending_bytes;
                                drop_bytes -= drop_bytes % 2; // 按整采样丢
                                pending.drain(..drop_bytes);
                            }
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                    }
                }

                // 2. 缓冲不足目标填充时，用「麦克风数据 + 静音」补到目标
                let padding = writer.buffered_frames();
                if padding < target_frames {
                    let need_frames = target_frames - padding;
                    let need_bytes = need_frames * 2;
                    let take = need_bytes.min(pending.len());
                    let take = take - (take % 2);

                    let mut mono: Vec<u8> = Vec::with_capacity(need_bytes);
                    if take > 0 {
                        mono.extend_from_slice(&pending[..take]);
                        pending.drain(..take);
                    }
                    mono.resize(need_bytes, 0);

                    match writer.write(&mono) {
                        Ok(n) if n > 0 => {
                            r_chunks.fetch_add(1, Ordering::Relaxed);
                            // 正常应写完全部；若只写了一部分，把未写部分放回队首（含静音）
                            if n < mono.len() {
                                let rest = mono[n..].to_vec();
                                pending.splice(0..0, rest);
                            }
                        }
                        Ok(_) => {}
                        Err(e) => {
                            log::error!("音频写入失败: {e}");
                            break;
                        }
                    }
                }

                std::thread::sleep(std::time::Duration::from_millis(2));
            }

            writer.stop();
            log::info!("音频输出线程退出");
        })
        .ok()?;

    match ready_rx.recv_timeout(std::time::Duration::from_secs(3)) {
        Ok(Ok(())) => {
            log::info!("音频输出已启动");
            Some(AudioOutput {
                handle: Some(handle),
                running,
                chunks_written: chunks,
            })
        }
        Ok(Err(e)) => {
            log::error!("音频输出初始化失败: {e}");
            let _ = handle.join();
            None
        }
        Err(_) => {
            running.store(false, Ordering::Relaxed);
            let _ = handle.join();
            None
        }
    }
}

#[cfg(not(windows))]
pub fn start_audio_output(_device_id: String, _rx: Receiver<Vec<u8>>) -> Option<AudioOutput> {
    None
}

/// 本地播放器（「本地播放」模式）。
///
/// 不经过 VB-Cable，直接把手机麦克风声音从**你自己的扬声器/耳机**放出来。
/// 适合「就想听听手机那边在说什么」「没装 OBS/VB-Cable 也想用」的场景。
pub struct LocalPlayer {
    handle: Option<JoinHandle<()>>,
    running: Arc<AtomicBool>,
    chunks_written: Arc<AtomicU64>,
    device_name: String,
}

impl LocalPlayer {
    pub fn chunks_written(&self) -> u64 {
        self.chunks_written.load(Ordering::Relaxed)
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for LocalPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 启动本地播放线程。
///
/// 输入是 16bit 单声道 48kHz PCM（Opus 解码输出）。
///
/// # 与 `start_audio_output` 的差别
///
/// 那个写虚拟声卡，**没有声音可听**（除非用户手动开「侦听」）；
/// 这个写真实扬声器，声音立刻能听到。
///
/// # 为什么自带节拍器
///
/// 网络音频到达是「一阵一阵」的（每 20ms 一包，偶尔抖动），
/// 而声卡需要**匀速**消费。所以这里用固定 10ms 节拍轮询，
/// 队列空就补静音，避免声卡 Stop/Start 造成咔哒声。
#[cfg(windows)]
pub fn start_local_player(rx: Receiver<Vec<u8>>) -> Option<LocalPlayer> {
    use linkcast_audio::SpeakerPlayer;

    let (ready_tx, ready_rx) = sync_channel::<Result<String, String>>(1);
    let running = Arc::new(AtomicBool::new(true));
    let chunks = Arc::new(AtomicU64::new(0));
    let r_running = running.clone();
    let r_chunks = chunks.clone();

    let handle = std::thread::Builder::new()
        .name("linkcast-local-player".into())
        .spawn(move || {
            let mut player = match SpeakerPlayer::open_default() {
                Ok(p) => {
                    let fmt = p.format();
                    let _ = ready_tx.send(Ok(format!(
                        "{}Hz {}ch",
                        fmt.sample_rate, fmt.channels
                    )));
                    p
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e.to_string()));
                    return;
                }
            };

            // 输入流的速率：48kHz 单声道 i16
            const IN_RATE: usize = 48_000;
            const IN_BPF: usize = 2;

            // 待播放队列，最多缓存 300ms，超出丢最旧的（宁可丢也不能延迟累积）
            const MAX_PENDING: usize = IN_RATE / 10 * 3 * IN_BPF;
            let mut pending: Vec<u8> = Vec::with_capacity(MAX_PENDING);

            while r_running.load(Ordering::Relaxed) {
                // 1. 把网络上来的数据全部收进 pending
                loop {
                    match rx.try_recv() {
                        Ok(data) => {
                            pending.extend_from_slice(&data);
                            if pending.len() > MAX_PENDING {
                                let drop_bytes = pending.len() - MAX_PENDING;
                                // 按整采样丢弃，避免奇数字节导致字节错位
                                let drop_bytes = drop_bytes - drop_bytes % IN_BPF;
                                pending.drain(..drop_bytes);
                            }
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            r_running.store(false, Ordering::Relaxed);
                            break;
                        }
                    }
                }

                // 2. 往声卡写，直到声卡缓冲满
                while !pending.is_empty() {
                    match player.write(&pending) {
                        Ok(n) if n > 0 => {
                            pending.drain(..n);
                            r_chunks.fetch_add(1, Ordering::Relaxed);
                        }
                        Ok(_) => break, // 设备缓冲满
                        Err(e) => {
                            log::error!("本地播放写入失败: {e}");
                            r_running.store(false, Ordering::Relaxed);
                            break;
                        }
                    }
                }

                // 3. 队列见底时补静音，保持声卡处于运行状态
                if pending.is_empty() {
                    let _ = player.write_silence(IN_RATE / 100); // 10ms 静音
                }

                std::thread::sleep(std::time::Duration::from_millis(10));
            }

            player.stop();
            log::info!("本地播放线程退出");
        })
        .ok()?;

    match ready_rx.recv_timeout(std::time::Duration::from_secs(3)) {
        Ok(Ok(fmt)) => {
            log::info!("本地播放已启动（{fmt}）");
            Some(LocalPlayer {
                handle: Some(handle),
                running,
                chunks_written: chunks,
                device_name: fmt,
            })
        }
        Ok(Err(e)) => {
            log::error!("本地播放启动失败: {e}");
            let _ = handle.join();
            None
        }
        Err(_) => {
            running.store(false, Ordering::Relaxed);
            let _ = handle.join();
            None
        }
    }
}

#[cfg(not(windows))]
pub fn start_local_player(_rx: Receiver<Vec<u8>>) -> Option<LocalPlayer> {
    None
}

/// 系统声音采集器（需求 A：把电脑声音发给手机）。
pub struct LoopbackSource {
    handle: Option<JoinHandle<()>>,
    running: Arc<AtomicBool>,
    chunks_captured: Arc<AtomicU64>,
}

impl LoopbackSource {
    pub fn chunks_captured(&self) -> u64 {
        self.chunks_captured.load(Ordering::Relaxed)
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for LoopbackSource {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 启动系统声音采集线程。
///
/// 采集到的 PCM 通过 `tx` 送出（有界队列，满了丢新的——音频丢旧数据会爆音）。
#[cfg(windows)]
pub fn start_loopback_source(tx: SyncSender<Vec<u8>>) -> Option<LoopbackSource> {
    use linkcast_audio::wasapi::LoopbackCapture;

    let running = Arc::new(AtomicBool::new(true));
    let chunks = Arc::new(AtomicU64::new(0));
    let r_running = running.clone();
    let r_chunks = chunks.clone();

    let handle = std::thread::Builder::new()
        .name("linkcast-loopback".into())
        .spawn(move || {
            let mut cap = match LoopbackCapture::open_default() {
                Ok(c) => c,
                Err(e) => {
                    log::error!("系统声音采集启动失败: {e}");
                    return;
                }
            };
            log::info!("系统声音采集已启动，格式 {:?}", cap.format());

            while r_running.load(Ordering::Relaxed) {
                match cap.read() {
                    Ok(Some(data)) => {
                        r_chunks.fetch_add(1, Ordering::Relaxed);
                        // 有界发送：满则丢（音频不能无限缓存）
                        match tx.try_send(data) {
                            Ok(()) => {}
                            Err(TrySendError::Full(_)) => {
                                log::trace!("音频采集队列满，丢弃一块");
                            }
                            Err(TrySendError::Disconnected(_)) => break,
                        }
                    }
                    Ok(None) => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(e) => {
                        log::error!("系统声音采集失败: {e}");
                        break;
                    }
                }
            }
            cap.stop();
            log::info!("系统声音采集线程退出");
        })
        .ok()?;

    Some(LoopbackSource {
        handle: Some(handle),
        running,
        chunks_captured: chunks,
    })
}

#[cfg(not(windows))]
pub fn start_loopback_source(_tx: SyncSender<Vec<u8>>) -> Option<LoopbackSource> {
    None
}

/// 创建有界媒体队列。
///
/// 容量取值理由：
/// - 视频 3 帧：解码端最多落后 3 帧（约 100ms），再多就该丢帧了
/// - 音频 20 块：20ms 一块，约 400ms 缓冲，足够吸收调度抖动
pub fn media_channel<T>(capacity: usize) -> (SyncSender<T>, Receiver<T>) {
    sync_channel(capacity)
}

/// 输出层总状态，供前端展示。
#[derive(Debug, Clone, serde::Serialize)]
pub struct OutputState {
    pub video_active: bool,
    pub audio_active: bool,
    pub loopback_active: bool,
    pub video_frames: u64,
    pub audio_chunks: u64,
    pub loopback_chunks: u64,
    /// 本地播放（直接出声）是否开启
    pub local_play_active: bool,
    /// 本地播放已消费的块数
    pub local_play_chunks: u64,
}

/// 输出层管理器：统一启停三个输出。
#[derive(Default)]
pub struct OutputManager {
    pub video: Option<VideoOutput>,
    pub audio: Option<AudioOutput>,
    pub loopback: Option<LoopbackSource>,
    /// 本地播放器（直接出声，不依赖 VB-Cable）
    pub local_play: Option<LocalPlayer>,
    /// 视频帧发送端（供引擎投喂）
    pub video_tx: Option<SyncSender<linkcast_video::Nv12Frame>>,
    /// 音频发送端
    pub audio_tx: Option<SyncSender<Vec<u8>>>,
    /// 本地播放的音频发送端
    pub local_play_tx: Option<SyncSender<Vec<u8>>>,
}

impl OutputManager {
    pub fn state(&self) -> OutputState {
        OutputState {
            video_active: self.video.is_some(),
            audio_active: self.audio.is_some(),
            loopback_active: self.loopback.is_some(),
            video_frames: self.video.as_ref().map(|v| v.frames_written()).unwrap_or(0),
            audio_chunks: self.audio.as_ref().map(|a| a.chunks_written()).unwrap_or(0),
            loopback_chunks: self
                .loopback
                .as_ref()
                .map(|l| l.chunks_captured())
                .unwrap_or(0),
            local_play_active: self.local_play.is_some(),
            local_play_chunks: self
                .local_play
                .as_ref()
                .map(|p| p.chunks_written())
                .unwrap_or(0),
        }
    }

    pub fn stop_all(&mut self) {
        if let Some(mut v) = self.video.take() {
            v.stop();
        }
        if let Some(mut a) = self.audio.take() {
            a.stop();
        }
        if let Some(mut l) = self.loopback.take() {
            l.stop();
        }
        if let Some(mut p) = self.local_play.take() {
            p.stop();
        }
        self.video_tx = None;
        self.audio_tx = None;
        self.local_play_tx = None;
    }
}

impl Drop for OutputManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_status_variants() {
        assert_ne!(OutputStatus::Idle, OutputStatus::Active);
        assert_ne!(OutputStatus::Stopped, OutputStatus::Unavailable);
    }

    #[test]
    fn manager_starts_empty() {
        let m = OutputManager::default();
        let s = m.state();
        assert!(!s.video_active);
        assert!(!s.audio_active);
        assert!(!s.loopback_active);
        assert_eq!(s.video_frames, 0);
    }

    #[test]
    fn media_channel_bounded() {
        let (tx, rx) = media_channel::<u8>(2);
        assert!(tx.try_send(1).is_ok());
        assert!(tx.try_send(2).is_ok());
        // 满了应返回 Full 而非阻塞
        assert!(matches!(tx.try_send(3), Err(TrySendError::Full(_))));
        assert_eq!(rx.recv().unwrap(), 1);
    }
}
