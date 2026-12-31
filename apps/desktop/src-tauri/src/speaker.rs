//! 扬声器下行链路（需求 A / B）
//!
//! # 两种使用场景
//!
//! **A. 戴耳机在外面听电脑的声音**
//!   电脑播放的内容（会议、视频、音乐）→ Opus 编码 → 手机耳机
//!
//! **B. 让它成为会议室的外放**
//!   同样是电脑声音 → 手机扬声器外放
//!
//! 两者技术上完全相同：都是「PC 系统声音 → 手机播放」。
//! 区别只在手机端选择用耳机还是扬声器输出。
//!
//! # 数据流
//!
//! ```text
//! WASAPI Loopback（采系统声音，48kHz 立体声 32bit float）
//!   → 降混为单声道 / 保持立体声
//!   → 重采样到 48kHz（通常已是）
//!   → 切成 20ms 帧
//!   → Opus 编码
//!   → UDP 发给手机
//! ```
//!
//! # 关键权衡
//!
//! **单声道 vs 立体声**：
//! 会议/语音用单声道足够且省一半带宽；
//! 但如果是听音乐/看视频，立体声体感明显更好。
//!
//! 本实现默认单声道（会议场景优先），并提供切立体声的开关。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

/// 每帧时长（毫秒）。与 linkcast-opus 的 FRAME_MS 保持一致（10ms）。
pub const FRAME_MS: u32 = 10;

/// 采样率，与 Opus 原生一致。
pub const SAMPLE_RATE: u32 = 48_000;

/// 一帧的采样数：48000 × 10 / 1000 = 480
pub const SAMPLES_PER_FRAME: usize = (SAMPLE_RATE as usize * FRAME_MS as usize) / 1000;

/// 扬声器链路统计。
#[derive(Debug, Clone, Copy, Default)]
pub struct SpeakerStats {
    /// 从系统采集到的块数
    pub captured_chunks: u64,
    /// 切成并编码的帧数
    pub frames_sent: u64,
    /// 因队列满丢弃的帧数
    pub frames_dropped: u64,
    /// 累计字节
    pub bytes_sent: u64,
}

/// 扬声器采集与编码线程。
pub struct SpeakerSource {
    handle: Option<JoinHandle<()>>,
    running: Arc<AtomicBool>,
    captured: Arc<AtomicU64>,
    frames: Arc<AtomicU64>,
    dropped: Arc<AtomicU64>,
}

impl SpeakerSource {
    /// 停止采集线程。
    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }

    pub fn stats(&self) -> SpeakerStats {
        SpeakerStats {
            captured_chunks: self.captured.load(Ordering::Relaxed),
            frames_sent: self.frames.load(Ordering::Relaxed),
            frames_dropped: self.dropped.load(Ordering::Relaxed),
            bytes_sent: 0,
        }
    }
}

impl Drop for SpeakerSource {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 帧化器：把任意长度的 PCM 切成固定 10ms 帧。
///
/// 保持为独立结构体是为了可测试——这是最容易出错的一段逻辑
/// （帧边界错位会导致播放爆音）。
pub struct PcmFramer {
    pending: Vec<i16>,
    frame_samples: usize,
}

impl PcmFramer {
    pub fn new() -> Self {
        Self {
            pending: Vec::with_capacity(SAMPLES_PER_FRAME * 4),
            frame_samples: SAMPLES_PER_FRAME,
        }
    }

    /// 推入 PCM，返回拼好的完整帧。
    pub fn push(&mut self, samples: &[i16]) -> Vec<Vec<i16>> {
        self.pending.extend_from_slice(samples);

        let mut frames = Vec::new();
        while self.pending.len() >= self.frame_samples {
            let frame: Vec<i16> = self.pending.drain(..self.frame_samples).collect();
            frames.push(frame);
        }
        frames
    }

    /// 当前积压的采样数（不含已发出的帧）。
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// # 阈值：2 帧（40ms）
    ///
    /// 原来取 5 帧（100ms）。但积压本身就等于延迟：
    /// 缓冲里压着 5 帧，播放端就比采集端慢 100ms，而且会一直保持。
    ///
    /// 收到 2 帧说明消费端确实跟不上了，这时丢掉多余部分、
    /// 只保留最新一帧更合理 —— 宁可偶尔断一小段，也不要稳定延迟 100ms。
    pub fn trim_if_backlogged(&mut self) -> bool {
        let max_pending = self.frame_samples * 2;
        if self.pending.len() > max_pending {
            let drop_count = self.pending.len() - self.frame_samples;
            self.pending.drain(..drop_count);
            log::debug!("扬声器队列积压，丢弃 {drop_count} 个采样");
            return true;
        }
        false
    }
}

impl Default for PcmFramer {
    fn default() -> Self {
        Self::new()
    }
}

/// 启动扬声器下行链路。
///
/// `on_frame`：每编码好一帧 PCM 就回调（调用方负责 Opus 编码与发送）。
///
/// 用回调而不是直接发 UDP，是为了让这个模块保持与网络解耦、可单测。

/// 判断播放设备名是否属于虚拟声卡 / 回环端。
///
/// 虚拟声卡（CABLE Input 等）正是我们**写入手机麦克风声音**的地方。
/// 如果从那里做设备回环采集，等于把用户自己说的话采回来再发给手机、
/// 再从手机外放出去，形成「手机麦克风 → 虚拟声卡 → 回环 → 手机外放
/// → 手机麦克风」的闭环。电脑本身没有声音时这个闭环最明显。
///
/// 因此设备回环**永远不选**虚拟声卡；宁可不发送系统声音，也不制造回声。
#[cfg(windows)]
fn is_virtual_playback_device(name: &str) -> bool {
    linkcast_audio::wasapi::is_virtual_playback_device_name(name)
}

/// 采集源：进程级回环（首选）或某个播放设备的回环（虚拟设备带回声抵消）。
#[cfg(windows)]
enum Capture {
    Process(linkcast_audio::process_loopback::ProcessLoopbackCapture),
    Device {
        cap: linkcast_audio::wasapi::LoopbackCapture,
        /// 仅虚拟声卡回环需要：从采样里减掉我们写入的手机麦克风
        canceller: Option<linkcast_audio::echo_ref::MicEchoCanceller>,
    },
}

#[cfg(windows)]
impl Capture {
    fn format(&self) -> linkcast_audio::AudioFormat {
        match self {
            Capture::Process(c) => c.format(),
            Capture::Device { cap, .. } => cap.format(),
        }
    }

    fn read(&mut self) -> Result<Option<Vec<u8>>, linkcast_audio::AudioError> {
        match self {
            Capture::Process(c) => c.read(),
            Capture::Device { cap, canceller } => match cap.read()? {
                Some(mut data) => {
                    if let Some(c) = canceller.as_mut() {
                        c.process(&mut data);
                    }
                    Ok(Some(data))
                }
                None => Ok(None),
            },
        }
    }

    fn stop(&self) {
        match self {
            Capture::Process(c) => c.stop(),
            Capture::Device { cap, .. } => cap.stop(),
        }
    }
}

/// 候选播放设备（id、名称、是否虚拟声卡），按优先级排序：
/// 默认播放设备 → 其余真实设备 → 其余虚拟设备。
///
/// 默认设备即使是 VB-Cable 也排第一：系统声音实际被路由到它，
/// 从别的「真实设备」回采只会采到静音（用户没插耳机时的典型情况）。
#[cfg(windows)]
fn capture_candidates() -> Vec<(String, String, bool)> {
    use linkcast_audio::wasapi::default_speaker_device;
    use linkcast_audio::enumerate_devices;

    let mut out: Vec<(String, String, bool)> = Vec::new();
    let mut push = |out: &mut Vec<(String, String, bool)>, id: String, name: String, virt: bool| {
        if !out.iter().any(|(x, _, _)| x == &id) {
            out.push((id, name, virt));
        }
    };

    if let Some(d) = default_speaker_device() {
        let virt = is_virtual_playback_device(&d.name);
        push(&mut out, d.id, d.name, virt);
    }

    if let Ok(inv) = enumerate_devices() {
        for d in &inv.speakers {
            if !is_virtual_playback_device(&d.name) {
                push(&mut out, d.id.clone(), d.name.clone(), false);
            }
        }
        for d in &inv.speakers {
            if is_virtual_playback_device(&d.name) {
                push(&mut out, d.id.clone(), d.name.clone(), true);
            }
        }
    }
    out
}

/// 打开当前最合适的系统声音采集源。
#[cfg(windows)]
fn open_best_capture() -> Option<(Capture, String)> {
    use linkcast_audio::echo_ref::MicEchoCanceller;
    use linkcast_audio::process_loopback::ProcessLoopbackCapture;
    use linkcast_audio::wasapi::LoopbackCapture;

    // 1. 进程级回环（Win11 / Server 2022+）：无论默认设备是真实声卡还是虚拟声卡，
    //    只采「除 LinkCast 自身以外」的进程声音，不需要减法，也没有回声。
    let self_pid = std::process::id();
    match ProcessLoopbackCapture::open_excluding(self_pid) {
        Ok(cap) => {
            log::info!("系统声音采集源: 进程级回环（已排除自身，无回声）");
            return Some((Capture::Process(cap), "进程级回环".into()));
        }
        Err(e) => {
            log::info!("进程级回环不可用（{e}），改用设备回环");
        }
    }

    // 2. 设备回环：紧跟系统默认播放设备。
    //    默认设备是虚拟声卡（例如没接耳机时的 CABLE Input）时，
    //    用回声抵消把手机麦克风从回环混音里减掉，既不丢系统声音也无回声。
    for (id, name, virtual_dev) in capture_candidates() {
        match LoopbackCapture::open_loopback_by_id(&id) {
            Ok(cap) => {
                if virtual_dev {
                    log::info!("系统声音采集源: {name}（虚拟声卡回环 + 回声抵消）");
                    let canceller = MicEchoCanceller::new(&id, cap.format());
                    return Some((
                        Capture::Device {
                            cap,
                            canceller: Some(canceller),
                        },
                        name,
                    ));
                } else {
                    log::info!("系统声音采集源: {name}（真实播放设备，无虚拟声卡回环）");
                    return Some((
                        Capture::Device {
                            cap,
                            canceller: None,
                        },
                        name,
                    ));
                }
            }
            Err(e) => log::warn!("打开播放设备 {name} 失败: {e}"),
        }
    }

    log::warn!("没有可用的系统声音采集设备（默认播放设备不可用？）");
    None
}

#[cfg(all(test, windows))]
mod device_pick_tests {
    use super::is_virtual_playback_device;

    #[test]
    fn virtual_devices_are_never_capture_candidates() {
        for name in [
            "CABLE Input (VB-Audio Virtual Cable)",
            "CABLE-A Input",
            "VB-Audio Voicemeeter VAIO",
            "ToDesk Virtual Audio",
            "Dummy Output",
        ] {
            assert!(is_virtual_playback_device(name), "应判定为虚拟: {name}");
        }
        for name in ["扬声器 (Realtek(R) Audio)", "Headphones (2- USB Audio)", "DELL U2720Q"] {
            assert!(!is_virtual_playback_device(name), "不应判定为虚拟: {name}");
        }
    }
}

#[cfg(windows)]
pub fn start(
    on_frame: Box<dyn Fn(Vec<i16>) + Send + 'static>,
) -> Option<SpeakerSource> {
    use linkcast_audio::convert::{to_mono_i16, SampleFormat};
    use linkcast_audio::wasapi::default_speaker_device;
    use std::time::{Duration, Instant};

    let running = Arc::new(AtomicBool::new(true));
    let captured = Arc::new(AtomicU64::new(0));
    let frames = Arc::new(AtomicU64::new(0));
    let dropped = Arc::new(AtomicU64::new(0));

    let r_running = running.clone();
    let r_captured = captured.clone();
    let r_frames = frames.clone();
    let r_dropped = dropped.clone();

    let handle = std::thread::Builder::new()
        .name("linkcast-speaker".into())
        .spawn(move || {
            // ============================================================
            // 采集源选择与热切换
            // ============================================================
            //
            // | 环境 | 采集源 | 回声处理 |
            // |---|---|---|
            // | Win11 / Server 2022+ | 进程级回环（排除自身） | 天然无回声、不挑设备 |
            // | Win10 + 默认真实声卡/耳机 | 默认设备回环 | 不采虚拟声卡，无回声 |
            // | Win10 + 默认虚拟声卡（如 CABLE Input） | 默认设备回环 + 回声抵消 | 减掉自己写入的麦克风 |
            //
            // 默认播放设备会在插拔耳机时切换，这里每 500ms 检查一次，
            // 发现变化就重开采集源，避免「插上耳机后有声音、拔掉又没声音」。
            let mut framer = PcmFramer::new();
            let mut current: Option<(Capture, linkcast_audio::AudioFormat)> = None;
            let mut active_default: Option<String> = None;
            let mut last_check = Instant::now();
            let mut warned_no_source = false;

            while r_running.load(Ordering::Relaxed) {
                if current.is_none() {
                    match open_best_capture() {
                        Some((cap, desc)) => {
                            let fmt = cap.format();
                            log::info!(
                                "扬声器采集已启动：{desc}（{}Hz {}ch {}bit）",
                                fmt.sample_rate,
                                fmt.channels,
                                fmt.bits_per_sample
                            );
                            if fmt.sample_rate != SAMPLE_RATE {
                                log::warn!(
                                    "系统采样率 {}Hz 与 Opus 的 {}Hz 不一致，需重采样",
                                    fmt.sample_rate,
                                    SAMPLE_RATE
                                );
                            }
                            active_default = default_speaker_device().map(|d| d.id);
                            current = Some((cap, fmt));
                            last_check = Instant::now();
                            warned_no_source = false;
                        }
                        None => {
                            if !warned_no_source {
                                log::error!(
                                    "系统声音采集启动失败：没有可用的播放设备，500ms 后重试"
                                );
                                warned_no_source = true;
                            }
                            std::thread::sleep(Duration::from_millis(500));
                            continue;
                        }
                    }
                }

                // 默认播放设备变化（插拔耳机/音箱、切换输出）→ 重开采集源
                if last_check.elapsed() >= Duration::from_millis(500) {
                    last_check = Instant::now();
                    let now_default = default_speaker_device().map(|d| d.id);
                    if now_default != active_default {
                        if let Some((cap, _)) = current.as_ref() {
                            cap.stop();
                        }
                        current = None;
                        log::info!("默认播放设备已切换，重新选择系统声音采集源");
                        continue;
                    }
                }

                let fmt = match current.as_ref() {
                    Some((_, f)) => *f,
                    None => continue,
                };
                let read_result = match current.as_mut() {
                    Some((cap, _)) => cap.read(),
                    None => continue,
                };
                let sample_fmt = SampleFormat::from_bits(fmt.bits_per_sample);

                match read_result {
                    Ok(Some(data)) => {
                        r_captured.fetch_add(1, Ordering::Relaxed);

                        // 统一转成 16bit 单声道（Opus 输入格式）
                        let mono = to_mono_i16(&data, fmt, sample_fmt);

                        for frame in framer.push(&mono) {
                            r_frames.fetch_add(1, Ordering::Relaxed);
                            on_frame(frame);
                        }

                        if framer.trim_if_backlogged() {
                            r_dropped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Ok(None) => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(e) => {
                        log::warn!("系统声音采集读取失败: {e}，将重新打开采集源");
                        if let Some((cap, _)) = current.as_ref() {
                            cap.stop();
                        }
                        current = None;
                        active_default = None;
                        std::thread::sleep(Duration::from_millis(200));
                    }
                }
            }

            if let Some((cap, _)) = current.take() {
                cap.stop();
            }
            log::info!("扬声器采集线程退出");
        })
        .ok()?;

    Some(SpeakerSource {
        handle: Some(handle),
        running,
        captured,
        frames,
        dropped,
    })
}

#[cfg(not(windows))]
pub fn start(
    _on_frame: Box<dyn Fn(Vec<i16>) + Send + 'static>,
) -> Option<SpeakerSource> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_size_matches_10ms() {
        // 48000 × 0.01 = 480
        assert_eq!(SAMPLES_PER_FRAME, 480);
    }

    #[test]
    fn framer_produces_exact_frames() {
        let mut f = PcmFramer::new();
        let frames = f.push(&vec![0i16; SAMPLES_PER_FRAME * 2 + 100]);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].len(), SAMPLES_PER_FRAME);
        assert_eq!(f.pending_len(), 100);
    }

    #[test]
    fn framer_accumulates_across_pushes() {
        let mut f = PcmFramer::new();
        // 分三次推入，总量刚好一帧
        let third = SAMPLES_PER_FRAME / 3;
        assert!(f.push(&vec![1i16; third]).is_empty());
        assert!(f.push(&vec![1i16; third]).is_empty());
        let frames = f.push(&vec![1i16; SAMPLES_PER_FRAME - 2 * third]);
        assert_eq!(frames.len(), 1);
        assert_eq!(f.pending_len(), 0);
    }

    #[test]
    fn framer_preserves_sample_values() {
        let mut f = PcmFramer::new();
        let input: Vec<i16> = (0..SAMPLES_PER_FRAME).map(|i| (i % 1000) as i16).collect();
        let frames = f.push(&input);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], input, "帧内容必须与输入一致");
    }

    #[test]
    fn backpressure_trims_old_samples() {
        let mut f = PcmFramer::new();
        // push 会立即把完整帧取走，pending 只留余数。
        // 真实场景中积压来自「编码/网络跟不上」——
        // 这里模拟：绕过 push，直接灌入远超 5 帧的数据。
        f.pending.extend(std::iter::repeat(0i16).take(SAMPLES_PER_FRAME * 10));
        assert_eq!(f.pending_len(), SAMPLES_PER_FRAME * 10);

        let trimmed = f.trim_if_backlogged();
        assert!(trimmed, "积压超过 5 帧应被裁剪");
        assert!(
            f.pending_len() <= SAMPLES_PER_FRAME * 5,
            "裁剪后应不超过 5 帧，实际 {}",
            f.pending_len()
        );
    }

    #[test]
    fn no_trim_when_normal() {
        let mut f = PcmFramer::new();
        f.push(&vec![0i16; 100]);
        assert!(!f.trim_if_backlogged(), "正常量不应裁剪");
    }

    #[test]
    fn empty_push_is_safe() {
        let mut f = PcmFramer::new();
        assert!(f.push(&[]).is_empty());
        assert_eq!(f.pending_len(), 0);
    }

    #[test]
    fn stats_default_zero() {
        let s = SpeakerStats::default();
        assert_eq!(s.frames_sent, 0);
        assert_eq!(s.captured_chunks, 0);
    }
}
