//! 媒体管线编排
//!
//! 把 UDP socket、接收引擎、输出层组装成一个可启停的整体。
//!
//! # 端口约定
//!
//! 媒体走 UDP，与信令（TCP 47120）分离：
//! - 手机 → 电脑（视频 + 麦克风）：UDP 47121
//! - 电脑 → 手机（系统声音）：UDP 47122
//!
//! 用固定端口而非动态协商，好处是：
//! - 防火墙只需放行两个固定端口，用户配置简单
//! - 断线重连不需要重新协商
//!
//! # 生命周期
//!
//! ```text
//! MediaPipeline::start()  → 绑定端口、启动输出、起接收循环
//!     ↓ 运行中
//! MediaPipeline::stop()   → 停接收、停输出、释放设备
//! ```
//!
//! 每次会话开始/结束各调用一次。

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::engine::{EngineControl, OutputFrame, ReceiveLoop};
use crate::output::{media_channel, OutputManager, OutputState};

/// 媒体端口（手机 → 电脑）。
pub const MEDIA_PORT_IN: u16 = 47121;
/// 媒体端口（电脑 → 手机）。
pub const MEDIA_PORT_OUT: u16 = 47122;

/// 管线统计。
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct PipelineStats {
    pub packets_received: u64,
    pub packets_sent: u64,
    pub bytes_received: u64,
    pub video_frames_in: u64,
    pub video_frames_dropped: u64,
    pub audio_frames_in: u64,
    /// 系统声音采集到的块数
    pub loopback_chunks: u64,
    pub jitter_depth_ms: u32,
}

/// 媒体管线。
pub struct MediaPipeline {
    control: EngineControl,
    outputs: OutputManager,
    running: Arc<AtomicBool>,
    packets_received: Arc<AtomicU64>,
    packets_sent: Arc<AtomicU64>,
    /// 接收循环线程
    recv_handle: Option<std::thread::JoinHandle<()>>,
    /// 手机地址（用于发送系统声音）
    peer_addr: Option<std::net::SocketAddr>,
    jitter_depth: Arc<AtomicU64>,
    /// 最近一次媒体包的来源地址（来自手机的端口）
    last_peer: Arc<Mutex<Option<std::net::SocketAddr>>>,
    /// 当前视频帧发送端。方向变化导致 OBS 输出重建时，可在运行中替换，
    /// 接收线程每帧取一次最新发送端。
    video_sink: Arc<Mutex<Option<std::sync::mpsc::SyncSender<linkcast_video::Nv12Frame>>>>,
    /// 当前画面方向：顺时针旋转角度（0/90/180/270）
    rotation: Arc<AtomicU32>,
    /// 旋转后是否沿竖直轴水平镜像
    mirror: Arc<AtomicBool>,
}

impl MediaPipeline {
    /// 启动管线。
    ///
    /// `width`/`height`/`fps` 来自协商结果。
    /// 返回 Err 表示端口绑定失败（通常是防火墙或其他程序占用）。
    pub async fn start(width: u32, height: u32, fps: u32) -> anyhow::Result<Self> {
        Self::start_with_outputs(width, height, fps, None, None).await
    }

    /// 启动管线并直接绑定输出队列。
    ///
    /// `video_tx`：解码后的 NV12 帧去向（OBS 虚拟摄像头）
    /// `audio_tx`：解码后的 PCM 去向（VB-Cable 虚拟麦克风）
    pub async fn start_with_outputs(
        width: u32,
        height: u32,
        fps: u32,
        video_tx: Option<std::sync::mpsc::SyncSender<linkcast_video::Nv12Frame>>,
        audio_tx: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    ) -> anyhow::Result<Self> {
        Self::start_with_all_outputs(width, height, fps, video_tx, audio_tx, None).await
    }

    /// 启动管线并绑定**全部**输出队列。
    ///
    /// `local_play_tx`：解码后的 PCM 去向（本地扬声器直接播放）。
    /// 与 `audio_tx` 可以同时存在——同一份 PCM 会被复制给两边，
    /// 这样「会议软件能听」和「自己也能听」互不影响。
    pub async fn start_with_all_outputs(
        width: u32,
        height: u32,
        fps: u32,
        video_tx: Option<std::sync::mpsc::SyncSender<linkcast_video::Nv12Frame>>,
        audio_tx: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
        local_play_tx: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    ) -> anyhow::Result<Self> {
        let sock_in = tokio::net::UdpSocket::bind(("0.0.0.0", MEDIA_PORT_IN))
            .await
            .map_err(|e| anyhow::anyhow!("绑定媒体端口 {MEDIA_PORT_IN} 失败: {e}"))?;

        let std_sock = {
            let s = sock_in.into_std()?;
            #[cfg(windows)]
            unsafe {
                use std::os::windows::io::AsRawSocket;
                extern "system" {
                    fn setsockopt(
                        s: usize,
                        level: i32,
                        optname: i32,
                        optval: *const i8,
                        optlen: i32,
                    ) -> i32;
                }
                const SOL_SOCKET: i32 = 0xFFFF;
                const SO_RCVBUF: i32 = 0x1002;
                let size: i32 = 4 * 1024 * 1024;
                setsockopt(
                    s.as_raw_socket() as usize,
                    SOL_SOCKET,
                    SO_RCVBUF,
                    &size as *const i32 as *const i8,
                    std::mem::size_of::<i32>() as i32,
                );
            }
            // 阻塞 + 短超时：数据一到立刻被唤醒（不要非阻塞轮询 + 2ms sleep，
            // 那会给每一帧平白增加 0~2ms 延迟）。
            s.set_read_timeout(Some(std::time::Duration::from_millis(15)))?;
            s
        };

        log::info!("媒体接收已监听 UDP {MEDIA_PORT_IN}");

        let control = EngineControl::new();
        let outputs = OutputManager::default();
        let running = Arc::new(AtomicBool::new(true));
        let packets_received = Arc::new(AtomicU64::new(0));
        let packets_sent = Arc::new(AtomicU64::new(0));
        let jitter_depth = Arc::new(AtomicU64::new(0));
        let last_peer: Arc<Mutex<Option<std::net::SocketAddr>>> =
            Arc::new(Mutex::new(None));

        // 视频输出槽 + 方向状态：接收线程与信令线程共享
        let video_sink: Arc<Mutex<Option<std::sync::mpsc::SyncSender<linkcast_video::Nv12Frame>>>> =
            Arc::new(Mutex::new(video_tx));
        let rotation = Arc::new(AtomicU32::new(0));
        let mirror = Arc::new(AtomicBool::new(false));

        // 接收循环：std 线程 + 阻塞 recv_from
        let r_running = running.clone();
        let r_packets = packets_received.clone();
        let r_control = control.clone();
        let r_jitter = jitter_depth.clone();
        let last_peer_for_recv = last_peer.clone();
        let r_video_sink = video_sink.clone();
        let r_rotation = rotation.clone();
        let r_mirror = mirror.clone();

        let sock = Arc::new(std_sock);
        let sock_for_recv = sock.clone();

        let recv_handle = std::thread::Builder::new()
            .name("linkcast-media-recv".into())
            .spawn(move || {
                let mut rl = ReceiveLoop::new(r_control.clone());
                let mut buf = vec![0u8; 2048];
                let mut last_jitter_update = 0u64;

                // 解码器绑定在此线程：不实现 Send，必须原地使用
                let mut decoder = match crate::decode::VideoDecoder::new(width, height) {
                    Ok(d) => Some(d),
                    Err(e) => {
                        log::error!("视频解码器初始化失败: {e}");
                        None
                    }
                };

                // Opus 解码器：把收到的音频包还原成 PCM
                let mut opus_decoder = match linkcast_opus::AudioDecoder::new(
                    linkcast_opus::SAMPLE_RATE,
                ) {
                    Ok(d) => Some(d),
                    Err(e) => {
                        log::error!("Opus 解码器初始化失败: {e}");
                        None
                    }
                };

                let mut decoded_frames: u64 = 0;
                let mut decode_failures: u64 = 0;
                let mut audio_decoded: u64 = 0;
                let mut audio_failed: u64 = 0;

                while r_running.load(Ordering::Relaxed) {
                    match sock_for_recv.recv_from(&mut buf) {
                        Ok((n, from)) => {
                            r_packets.fetch_add(1, Ordering::Relaxed);
                            *last_peer_for_recv.lock().unwrap() = Some(from);

                            let now = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as u64)
                                .unwrap_or(0);

                            for frame in rl.on_datagram(&buf[..n], now) {
                                match frame {
                                    OutputFrame::Video(v) => {
                                        // 真正解码：H.264 → NV12
                                        let decoded = decoder.as_mut().and_then(|d| {
                                            d.decode(&v.data, v.is_keyframe)
                                        });

                                        match decoded {
                                            Some(nv12) => {
                                                decoded_frames += 1;
                                                r_control
                                                    .stats
                                                    .video_frames_out
                                                    .fetch_add(1, Ordering::Relaxed);
                                                // 按手机上报的方向旋转/镜像后再送入输出队列。
                                                // 只在实际存在输出时做变换，避免无谓的整帧拷贝。
                                                let sink = r_video_sink
                                                    .lock()
                                                    .ok()
                                                    .and_then(|g| g.clone());
                                                if let Some(tx) = sink {
                                                    let rot = r_rotation.load(Ordering::Relaxed);
                                                    let mir = r_mirror.load(Ordering::Relaxed);
                                                    let frame = if rot == 0 && !mir {
                                                        nv12
                                                    } else {
                                                        linkcast_video::transform_nv12(
                                                            &nv12, rot, mir,
                                                        )
                                                    };
                                                    let _ = tx.try_send(frame);
                                                }
                                            }
                                            None => {
                                                decode_failures += 1;
                                                r_control
                                                    .stats
                                                    .decode_errors
                                                    .fetch_add(1, Ordering::Relaxed);
                                            }
                                        }
                                    }
                                    OutputFrame::Audio(packet) => {
                                        // Opus 解码 → PCM → 写入虚拟声卡
                                        let pcm = opus_decoder
                                            .as_mut()
                                            .and_then(|d| d.decode(&packet));

                                        match pcm {
                                            Some(samples) => {
                                                audio_decoded += 1;
                                                r_control
                                                    .stats
                                                    .audio_frames_out
                                                    .fetch_add(1, Ordering::Relaxed);
                                                let bytes =
                                                    linkcast_audio::convert::i16_to_bytes(&samples);
                                                // 同一份 PCM 分发给虚拟声卡与本地播放
                                                if let Some(tx) = audio_tx.as_ref() {
                                                    let _ = tx.try_send(bytes.clone());
                                                }
                                                if let Some(tx) = local_play_tx.as_ref() {
                                                    let _ = tx.try_send(bytes);
                                                }
                                            }
                                            None => {
                                                audio_failed += 1;
                                                // 丢包隐藏：生成补偿音频，避免静音空洞
                                                if let Some(silence) =
                                                    opus_decoder.as_mut().and_then(|d| d.conceal_loss())
                                                {
                                                    let bytes = linkcast_audio::convert::i16_to_bytes(&silence);
                                                    if let Some(tx) = audio_tx.as_ref() {
                                                        let _ = tx.try_send(bytes.clone());
                                                    }
                                                    if let Some(tx) = local_play_tx.as_ref() {
                                                        let _ = tx.try_send(bytes);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // 每 500ms 更新一次抖动深度
                            if now.saturating_sub(last_jitter_update) > 500 {
                                r_jitter.store(rl.jitter_depth() as u64, Ordering::Relaxed);
                                last_jitter_update = now;
                            }
                        }
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                || e.kind() == std::io::ErrorKind::TimedOut =>
                        {
                            // 15ms 内没有新包：回到循环顶部检查 running 即可
                            continue;
                        }
                        Err(e) => {
                            log::warn!("媒体接收错误: {e}");
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                    }
                }

                log::info!(
                    "媒体接收线程退出（视频 {decoded_frames} 帧/失败 {decode_failures}，音频 {audio_decoded} 帧/失败 {audio_failed}）"
                );
            })?;

        if recv_handle.is_finished() {
            log::warn!("媒体接收线程启动后立即退出");
        }

        let _ = (width, height, fps);

        Ok(Self {
            control,
            outputs,
            running,
            packets_received,
            packets_sent,
            recv_handle: Some(recv_handle),
            peer_addr: None,
            jitter_depth,
            last_peer,
            video_sink,
            rotation,
            mirror,
        })
    }

    /// 记录手机地址（收到第一个媒体包后得知）。
    pub fn set_peer(&mut self, addr: std::net::SocketAddr) {
        self.peer_addr = Some(addr);
    }

    pub fn peer(&self) -> Option<std::net::SocketAddr> {
        // 优先用信令阶段记录的地址，回退到媒体包来源地址
        self.peer_addr
            .or_else(|| *self.last_peer.lock().unwrap())
    }

    pub fn control(&self) -> &EngineControl {
        &self.control
    }

    /// 接管已在别处创建好的输出（视频/音频/回环/本地播放）。
    ///
    /// 为什么不在 start 里创建：输出对象包含不可 Send 的资源
    /// （WASAPI COM 接口、共享内存视图），必须在创建线程内使用。
    /// 因此由调用方先创建，再交给管线统一管理生命周期。
    pub fn attach_outputs(
        &mut self,
        video: Option<crate::output::VideoOutput>,
        audio: Option<crate::output::AudioOutput>,
        loopback: Option<crate::output::LoopbackSource>,
    ) {
        self.outputs.video = video;
        self.outputs.audio = audio;
        self.outputs.loopback = loopback;
    }

    /// 接管本地播放器（发送端已在 `start_with_all_outputs` 时接好）。
    pub fn attach_local_player(&mut self, player: crate::output::LocalPlayer) {
        self.outputs.local_play = Some(player);
    }

    /// 更新画面方向（顺时针角度 + 旋转后水平镜像）。可在推流中调用。
    pub fn set_orientation(&mut self, rotation: u32, mirror: bool) {
        let r = rotation % 360;
        let r = if r % 90 == 0 { r } else { 0 };
        self.rotation.store(r, Ordering::Relaxed);
        self.mirror.store(mirror, Ordering::Relaxed);
        log::info!("视频方向更新: 顺时针 {r}°，镜像={mirror}");
    }

    /// 当前画面方向（顺时针角度，是否镜像）。
    pub fn orientation(&self) -> (u32, bool) {
        (
            self.rotation.load(Ordering::Relaxed),
            self.mirror.load(Ordering::Relaxed),
        )
    }

    /// 当前是否已有活动的视频输出（OBS 虚拟摄像头）。
    pub fn has_video_output(&self) -> bool {
        self.outputs.video.is_some()
    }

    /// 按新的输出宽高重建视频输出（OBS 共享内存宽高创建后不可变）。
    ///
    /// 仅在已有视频输出时生效；旧输出停止后旧发送端失效，
    /// 接收线程会立即改用新通道，期间丢帧属于预期。
    #[cfg(windows)]
    pub fn replace_video_output(&mut self, width: u32, height: u32, fps: u32) -> bool {
        self.outputs.video_tx = None;
        if let Ok(mut g) = self.video_sink.lock() {
            *g = None;
        }
        if let Some(mut old) = self.outputs.video.take() {
            old.stop();
        }
        let (tx, rx) = media_channel(2);
        match crate::output::start_video_output(width, height, fps, rx) {
            Some(out) => {
                self.outputs.video = Some(out);
                self.outputs.video_tx = Some(tx.clone());
                if let Ok(mut g) = self.video_sink.lock() {
                    *g = Some(tx);
                }
                log::info!("视频输出已重建为 {width}x{height}@{fps}");
                true
            }
            None => {
                log::warn!("视频输出重建失败 {width}x{height}（OBS 虚拟摄像头不可用？）");
                false
            }
        }
    }

    #[cfg(not(windows))]
    pub fn replace_video_output(&mut self, width: u32, height: u32, _fps: u32) -> bool {
        let _ = (width, height);
        false
    }

    pub fn stats(&self) -> PipelineStats {
        let e = self.control.stats();
        PipelineStats {
            packets_received: self.packets_received.load(Ordering::Relaxed),
            packets_sent: self.packets_sent.load(Ordering::Relaxed),
            bytes_received: e.bytes_in,
            video_frames_in: e.video_frames_in,
            video_frames_dropped: e.video_frames_dropped,
            audio_frames_in: e.audio_frames_in,
            loopback_chunks: self.outputs.state().loopback_chunks,
            jitter_depth_ms: self.jitter_depth.load(Ordering::Relaxed) as u32,
        }
    }

    pub fn output_state(&self) -> OutputState {
        self.outputs.state()
    }

    /// 启动视频输出（写入 OBS 虚拟摄像头）。
    #[cfg(windows)]
    pub fn enable_video_output(&mut self, width: u32, height: u32, fps: u32) -> bool {
        let (tx, rx) = media_channel(2);
        match crate::output::start_video_output(width, height, fps, rx) {
            Some(out) => {
                self.outputs.video = Some(out);
                self.outputs.video_tx = Some(tx.clone());
                if let Ok(mut g) = self.video_sink.lock() {
                    *g = Some(tx);
                }
                log::info!("视频输出已就绪 {width}x{height}");
                true
            }
            None => {
                log::warn!("视频输出不可用（未安装 OBS 虚拟摄像头？）");
                false
            }
        }
    }

    /// 启动音频输出（写入 VB-Cable）。
    #[cfg(windows)]
    pub fn enable_audio_output(&mut self, device_id: String) -> bool {
        let (tx, rx) = media_channel(6);
        match crate::output::start_audio_output(device_id, rx) {
            Some(out) => {
                self.outputs.audio = Some(out);
                self.outputs.audio_tx = Some(tx);
                log::info!("音频输出已就绪");
                true
            }
            None => {
                log::warn!("音频输出不可用（未安装 VB-Cable？）");
                false
            }
        }
    }

    /// 启动本地播放（直接出声）。
    ///
    /// 注意：正常流程下本地播放是在 `start_with_all_outputs` 之前创建好的，
    /// 这个方法只用于「会话中途用户临时开启本地播放」。
    /// 由于接收线程已经启动、发送端固定，运行时开关需要重建管线，
    /// 因此这里只创建播放器，调用方应重连以生效。
    #[cfg(windows)]
    pub fn enable_local_play(&mut self) -> bool {
        let (tx, rx) = media_channel(6);
        match crate::output::start_local_player(rx) {
            Some(p) => {
                self.outputs.local_play = Some(p);
                self.outputs.local_play_tx = Some(tx);
                log::info!("本地播放已就绪");
                true
            }
            None => {
                log::warn!("本地播放不可用（没有可用的播放设备？）");
                false
            }
        }
    }

    /// 启动系统声音采集（需求 A）。
    #[cfg(windows)]
    pub fn enable_loopback(&mut self) -> bool {
        let (tx, _rx) = media_channel::<Vec<u8>>(20);
        match crate::output::start_loopback_source(tx) {
            Some(src) => {
                self.outputs.loopback = Some(src);
                log::info!("系统声音采集已就绪");
                true
            }
            None => false,
        }
    }

    /// 停止管线并释放所有设备。
    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        self.control.stop();
        if let Some(h) = self.recv_handle.take() {
            let _ = h.join();
        }
        self.outputs.stop_all();
        log::info!("媒体管线已停止");
    }
}

impl Drop for MediaPipeline {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_are_distinct_from_signaling() {
        assert_ne!(MEDIA_PORT_IN, MEDIA_PORT_OUT);
        assert_ne!(MEDIA_PORT_IN, linkcast_core::SIGNALING_PORT);
        assert_ne!(MEDIA_PORT_OUT, linkcast_core::SIGNALING_PORT);
    }

    #[test]
    fn pipeline_stats_default() {
        let s = PipelineStats::default();
        assert_eq!(s.packets_received, 0);
        assert_eq!(s.jitter_depth_ms, 0);
    }

    #[tokio::test]
    async fn pipeline_starts_and_stops() {
        // 端口可能被其他测试占用，失败时跳过
        let Ok(mut p) = MediaPipeline::start(640, 480, 30).await else {
            eprintln!("跳过：媒体端口被占用");
            return;
        };
        let stats = p.stats();
        assert_eq!(stats.packets_received, 0);
        p.stop();
    }
}
