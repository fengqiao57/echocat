//! JNI 桥接：供 Android Kotlin 层调用
//!
//! # 设计原则
//!
//! 跨语言调用必须**少而粗**：
//! - 每秒只调用 30 次（视频帧），不是每像素
//! - 传的是编码后的数据（KB 级），不是原始帧（MB 级）
//! - 状态查询走一次性返回，不轮询
//!
//! # 调用时序
//!
//! ```text
//! Kotlin: LinkCastNative.connect(host, code)
//!   → Rust: 握手、协商、返回分辨率
//! Kotlin: 启动 CameraX + MediaCodec（用协商的分辨率）
//!   → 每编码一帧调用 LinkCastNative.pushVideo(data, isKey)
//!   → 每采集一块音频调用 LinkCastNative.pushPcm(data)
//! Kotlin: LinkCastNative.disconnect()
//! ```

#![cfg(target_os = "android")]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jint, jlong, jstring};
use jni::JNIEnv;

use linkcast_transport::packet::MediaKind;
use linkcast_transport::sender::MediaSender;

/// 全局会话状态。
///
/// 为什么用全局而不是把句柄传回 Kotlin：
/// JNI 跨语言持有 Rust 对象需要小心翼翼地管理生命周期，
/// 而本应用只有一个会话，用全局单例最简单也最不容易出错。
struct GlobalState {
    sender: MediaSender,
    socket: Option<std::net::UdpSocket>,
    running: AtomicBool,
    /// 对端地址（电脑）
    peer: Option<SocketAddr>,
    video_frames: AtomicU64,
    audio_frames: AtomicU64,
    bytes: AtomicU64,
    /// 协商出的分辨率，供 Kotlin 配置编码器
    width: AtomicI32,
    height: AtomicI32,
    fps: AtomicI32,
}

/// 上行音频编码状态（独立锁）。
///
/// 与 GlobalState 分开，避免 Opus 编码期间阻塞视频帧的分段/发送。
/// 仍然由同一把锁保护，因为 Opus 编码器只能在单线程里串行使用。
struct AudioCodecState {
    encoder: Option<linkcast_opus::AudioEncoder>,
    /// 静音检测：静音时降低发送频率
    silence: linkcast_opus::SilenceDetector,
}

static AUDIO_CODEC: OnceLock<&'static Mutex<AudioCodecState>> = OnceLock::new();

fn audio_codec() -> &'static Mutex<AudioCodecState> {
    AUDIO_CODEC.get_or_init(|| {
        Box::leak(Box::new(Mutex::new(AudioCodecState {
            encoder: None,
            silence: linkcast_opus::SilenceDetector::new(),
        })))
    })
}

/// 全局状态。
///
/// # 为什么用 Box::leak 而不是 OnceLock
///
/// `OnceLock<Mutex<T>>` 在进程退出时会析构内部的 Mutex。
/// 但 Android 上 JNI 线程可能在退出流程中仍在访问它，
/// 导致 `pthread_mutex_lock called on a destroyed mutex` 直接 SIGABRT。
///
/// `Box::leak` 让这份状态与进程同生命周期、永不析构，
/// 彻底消除这个竞态。内存只有一份几十字节，泄漏也无所谓。
static STATE: OnceLock<&'static Mutex<GlobalState>> = OnceLock::new();

/// 强回声抑制：手机外放正在播放较响的声音时，暂停上传麦克风（半双工）。
static STRONG_ECHO_GUARD: AtomicBool = AtomicBool::new(true);

/// 上一次下行「有明显声音」的时间（毫秒）。
static DOWNLINK_LAST_LOUD_MS: AtomicU64 = AtomicU64::new(0);

/// 链路延迟 / 码率（由保活线程每秒写入，供界面显示）。
static LINK_LATENCY_MS: AtomicU64 = AtomicU64::new(0);
static LINK_BITRATE_KBPS: AtomicU64 = AtomicU64::new(0);

/// 单调时钟（毫秒）。用于回声抑制窗口等前后比较，避免系统时间被校准后
/// 出现「永远在抑制」或「永远不抑制」。
fn now_ms() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

pub fn set_strong_echo_guard(enabled: bool) {
    STRONG_ECHO_GUARD.store(enabled, Ordering::Relaxed);
    log::info!("强回声抑制: {}", if enabled { "开" } else { "关" });
}

pub fn strong_echo_guard() -> bool {
    STRONG_ECHO_GUARD.load(Ordering::Relaxed)
}

pub fn record_link_stats(latency_ms: u32, bitrate_kbps: u32) {
    LINK_LATENCY_MS.store(latency_ms as u64, Ordering::Relaxed);
    LINK_BITRATE_KBPS.store(bitrate_kbps as u64, Ordering::Relaxed);
}

fn state() -> &'static Mutex<GlobalState> {
    STATE.get_or_init(|| {
        Box::leak(Box::new(Mutex::new(GlobalState {
            sender: MediaSender::new(),
            socket: None,
            running: AtomicBool::new(false),
            peer: None,
            video_frames: AtomicU64::new(0),
            audio_frames: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            width: AtomicI32::new(1280),
            height: AtomicI32::new(720),
            fps: AtomicI32::new(30),
        })))
    })
}

/// 当前是否正在推流。
fn is_running() -> bool {
    state()
        .lock()
        .map(|st| st.running.load(Ordering::Relaxed))
        .unwrap_or(false)
}

/// 连接电脑并完成握手协商。
///
/// 返回协商出的宽高打包值：`(width << 16) | height`。
/// 0 表示失败；负数表示错误码：
///   -1 = 参数无效
///   -2 = TCP 连接失败
///   -3 = 握手超时/失败
///   -4 = 配对被拒绝
///   -5 = 协商失败
#[no_mangle]
pub extern "system" fn Java_app_linkcast_mobile_LinkCastNative_connect(
    mut env: JNIEnv,
    _class: JClass,
    host: JString,
    code: JString,
) -> jint {
    let host: String = match env.get_string(&host) {
        Ok(s) => s.into(),
        Err(_) => return -1,
    };
    let code: String = match env.get_string(&code) {
        Ok(s) => s.into(),
        Err(_) => return -1,
    };

    // 用阻塞实现，避免与 Tauri 的 tokio 运行时冲突导致 SIGABRT
    match crate::connect::connect_blocking(&host, &code) {
        Ok(result) => {
            log::info!(
                "握手成功：{}x{}@{}fps → {}",
                result.video.width,
                result.video.height,
                result.video.fps,
                host
            );

            // 建立 UDP 媒体通道
            let udp = match std::net::UdpSocket::bind("0.0.0.0:0") {
                Ok(s) => s,
                Err(e) => {
                    log::error!("UDP 绑定失败: {e}");
                    return -2;
                }
            };
            let media_addr = match format!("{host}:{MEDIA_PORT_IN}").parse::<SocketAddr>() {
                Ok(a) => a,
                Err(_) => return -1,
            };
            if let Err(e) = udp.connect(media_addr) {
                log::error!("UDP 连接失败: {e}");
                return -2;
            }

            let mut st = state().lock().unwrap();
            st.socket = Some(udp);
            st.peer = Some(media_addr);
            st.running.store(true, Ordering::Relaxed);
            st.video_frames.store(0, Ordering::Relaxed);
            st.audio_frames.store(0, Ordering::Relaxed);
            st.bytes.store(0, Ordering::Relaxed);
            st.width.store(result.video.width as i32, Ordering::Relaxed);
            st.height.store(result.video.height as i32, Ordering::Relaxed);
            st.fps.store(result.video.fps as i32, Ordering::Relaxed);
            drop(st);
            {
                let mut codec = audio_codec().lock().unwrap();
                codec.encoder = None;
                codec.silence.reset();
            }

            // 启动局域网广播，让 PC 能自动发现本机
            start_announce(crate::jni_callback::device_name(), 47120);

            // 启动下行音频接收（电脑声音 → 手机耳机/扬声器）
            //
            // 这是「手机当电脑扬声器」的实现。与上传方向（手机麦克风 → 电脑）
            // 互相独立，各用各的端口：
            //   上传：手机 → 电脑:47121
            //   下行：电脑 → 手机:47122
            start_speaker_downlink(host);

            ((result.video.width as i32) << 16) | (result.video.height as i32 & 0xFFFF)
        }
        Err(e) => {
            log::error!("连接失败: {}", e.message());
            e.code()
        }
    }
}
/// 电脑端媒体端口（手机发往电脑）
const MEDIA_PORT_IN: u16 = 47121;

/// 获取协商出的视频参数。返回 `(width << 16) | height`。
#[no_mangle]
pub extern "system" fn Java_app_linkcast_mobile_LinkCastNative_getVideoSize(
    _env: JNIEnv,
    _class: JClass,
) -> jint {
    let st = state().lock().unwrap();
    let w = st.width.load(Ordering::Relaxed);
    let h = st.height.load(Ordering::Relaxed);
    (w << 16) | (h & 0xFFFF)
}

/// 获取协商出的帧率。
#[no_mangle]
pub extern "system" fn Java_app_linkcast_mobile_LinkCastNative_getFps(
    _env: JNIEnv,
    _class: JClass,
) -> jint {
    state().lock().unwrap().fps.load(Ordering::Relaxed)
}

/// 推送一帧编码后的视频。
///
/// `is_key` 表示是否为关键帧（关键帧必须带 SPS/PPS）。
#[no_mangle]
pub extern "system" fn Java_app_linkcast_mobile_LinkCastNative_pushVideo(
    env: JNIEnv,
    _class: JClass,
    data: jni::objects::JByteArray,
    is_key: jboolean,
    timestamp_ms: jlong,
) {
    let Ok(bytes) = env.convert_byte_array(&data) else {
        return;
    };

    let mut st = state().lock().unwrap();
    if !st.running.load(Ordering::Relaxed) {
        return;
    }

    // 摄像头开关关闭时不发送。Kotlin 侧已经停掉相机（setFeature），
    // 这里再拦一道，防止开关切换瞬间还有在途帧漏出去。
    if !crate::commands::current_features().camera {
        return;
    }

    let dg = st.sender.prepare_frame(
        MediaKind::Video,
        timestamp_ms as u32,
        is_key != 0,
        &bytes,
    );

    if let Some(sock) = st.socket.as_ref() {
        let mut total = 0usize;
        for d in &dg {
            if sock.send(d).is_ok() {
                total += d.len();
            }
        }
        st.bytes.fetch_add(total as u64, Ordering::Relaxed);
    }
    st.video_frames.fetch_add(1, Ordering::Relaxed);
}

/// 推送一块**原始 PCM** 麦克风数据（16bit 单声道 48kHz）。
///
/// 推荐用这个而非 `pushAudio`：编码放在 Rust 里能避免
/// Kotlin 每次采集都跨境调用。
#[no_mangle]
pub extern "system" fn Java_app_linkcast_mobile_LinkCastNative_pushPcm(
    env: JNIEnv,
    _class: JClass,
    data: jni::objects::JByteArray,
    timestamp_ms: jlong,
) {
    let Ok(bytes) = env.convert_byte_array(&data) else {
        return;
    };

    // 轻量状态只做开关/特性检查，尽快释放全局锁；
    // 原来这里持锁做 Opus 编码 + 分段 + 发送，会和 pushVideo 抢同一把锁。
    if !is_running() || !crate::commands::current_features().microphone {
        return;
    }

    let pcm = linkcast_opus::bytes_to_i16(&bytes);

    // 强回声抑制：下行正在播放明显声音时，暂停上行麦克风。
    //
    // # 为什么需要半双工
    //
    // 手机外放 → 手机麦克风 的声学回声，硬件 AEC 在不同机型上效果不一；
    // 这里用最可靠的方式兜底：外放有声时不上传麦克风，声音一停立刻恢复。
    // 对「手机当扬声器」场景无感；开会时对方说话期间自己不能插话，
    // 但换来的是完全没有回声。可在设置里关闭。
    if STRONG_ECHO_GUARD.load(Ordering::Relaxed) {
        let last = DOWNLINK_LAST_LOUD_MS.load(Ordering::Relaxed);
        // 400ms 静默窗口 + 更灵敏的峰值阈值（120 ≈ -49 dBFS）：
        // 手机外放音量很小时也能被判定为「下行有声」，避免小声外放被麦克风拾取成回声。
        if last > 0 && now_ms().saturating_sub(last) < 400 {
            return;
        }
    }

    // 静音抑制：长时间静音时大幅降低发送频率（省流量），但**不能完全停**。
    //
    // 为什么不能停：
    // - 接收端需要持续收到音频包来维持抖动缓冲与 Opus 解码器状态，
    //   完全断流会让会议软件那边的麦克风电平变成死寂，
    //   恢复说话时还要重新等缓冲建立，听起来像「第一句话被吃掉」。
    // - 判断依据只有 RMS，底噪低的设备（模拟器、部分手机的降噪麦克风）
    //   会被误判成静音，导致整条音频链路静默——真机联调时踩过。
    //
    // 所以：静音时每 20 帧（约 200ms）仍送一帧，保证链路不哑。
    let packets = {
        let mut codec = audio_codec().lock().unwrap();
        if codec.encoder.is_none() {
            match linkcast_opus::AudioEncoder::new(linkcast_opus::SAMPLE_RATE) {
                Ok(e) => codec.encoder = Some(e),
                Err(e) => {
                    log::error!("Opus 编码器初始化失败: {e}");
                    return;
                }
            }
        }
        let silent = codec.silence.is_silent(&pcm);
        if silent && codec.silence.silent_frames() > 100 {
            let n = codec.silence.silent_frames();
            if n % 20 != 0 {
                return;
            }
        }
        match codec.encoder.as_mut() {
            Some(encoder) => encoder.encode(&pcm),
            None => return,
        }
    };

    if packets.is_empty() {
        return;
    }

    // 只有分段编号与真正发包需要串行化：视频帧与音频帧仍共用同一个
    // MediaSender 的 frame_id 序列（接收端按 frame_id 重组，不能各发各的），
    // 但耗时的 Opus 编码已经在锁外完成。
    let mut st = state().lock().unwrap();
    if !st.running.load(Ordering::Relaxed) {
        return;
    }

    // 先准备所有 datagram，避免同时持有 socket 不可变借用与 sender 可变借用
    let mut all_datagrams: Vec<Vec<u8>> = Vec::new();
    for packet in &packets {
        let dg = st
            .sender
            .prepare_frame(MediaKind::MicUp, timestamp_ms as u32, false, packet);
        all_datagrams.extend(dg);
    }

    let mut total = 0usize;
    if let Some(sock) = st.socket.as_ref() {
        for d in &all_datagrams {
            if sock.send(d).is_ok() {
                total += d.len();
            }
        }
    }
    st.bytes.fetch_add(total as u64, Ordering::Relaxed);
    st.audio_frames.fetch_add(packets.len() as u64, Ordering::Relaxed);
}

/// 推送一个已编码的 Opus 包（Kotlin 侧自行编码时使用）。
#[no_mangle]
pub extern "system" fn Java_app_linkcast_mobile_LinkCastNative_pushAudio(
    env: JNIEnv,
    _class: JClass,
    data: jni::objects::JByteArray,
    timestamp_ms: jlong,
) {
    let Ok(bytes) = env.convert_byte_array(&data) else {
        return;
    };

    let mut st = state().lock().unwrap();
    if !st.running.load(Ordering::Relaxed) {
        return;
    }

    // 麦克风开关关闭时不发送已编码的 Opus 包。
    if !crate::commands::current_features().microphone {
        return;
    }

    let dg = st
        .sender
        .prepare_frame(MediaKind::MicUp, timestamp_ms as u32, false, &bytes);

    let mut total = 0usize;
    if let Some(sock) = st.socket.as_ref() {
        for d in &dg {
            if sock.send(d).is_ok() {
                total += d.len();
            }
        }
    }
    st.bytes.fetch_add(total as u64, Ordering::Relaxed);
    st.audio_frames.fetch_add(1, Ordering::Relaxed);
}

/// 停止发送并释放 socket。
#[no_mangle]
pub extern "system" fn Java_app_linkcast_mobile_LinkCastNative_stopMedia(
    _env: JNIEnv,
    _class: JClass,
) {
    let mut st = state().lock().unwrap();
    st.running.store(false, Ordering::Relaxed);

    // 先取统计数据（后面要 drop 锁）
    let video_frames = st.video_frames.load(Ordering::Relaxed);
    let audio_frames = st.audio_frames.load(Ordering::Relaxed);
    let total_bytes = st.bytes.load(Ordering::Relaxed);

    st.socket = None;
    st.peer = None;
    drop(st);
    {
        let mut codec = audio_codec().lock().unwrap();
        codec.encoder = None;
        codec.silence.reset();
    }

    // ============================================================
    // 同时停掉「电脑声音 → 手机」的下行接收
    // ============================================================
    //
    // # 踩过的坑：第二次连接手机听不到电脑声音
    //
    // `start_speaker_downlink` 用 `DOWNLINK_RUNNING.swap(true)` 防止重复启动。
    // 但如果停止时不清这个标志，第二次连接会看到「已在运行」直接 return，
    // **下行线程再也不会被创建** —— 手机端静音，且日志里没有任何报错。
    //
    // 之前 `stop_speaker_downlink` 写了却没有任何调用点，
    // 正属于这类「断过一次就永久失效」的 bug。
    crate::jni_bridge::stop_speaker_downlink();

    // 关闭信令连接：让电脑端立即进入「已断开」，也避免本机保活线程继续空转。
    //
    // 本地断开与电脑端断开都会走到 stopMedia：
    //   - 本地断开：UI 调 disconnect_desktop → call_stop → stopMedia → 这里
    //   - 电脑端断开：保活线程读到 Bye/EOF → call_stop → stopMedia → 这里
    // shutdown_signaling 内部是幂等的，重复调用没有副作用。
    crate::connect::shutdown_signaling();

    log::info!(
        "媒体发送端已停止（视频 {} 帧 / 音频 {} 包 / {} 字节）",
        video_frames,
        audio_frames,
        total_bytes
    );
}

/// 获取统计信息（JSON 字符串）。
///
/// 一次性返回，避免 Kotlin 侧多次跨 JNI 取值。
#[no_mangle]
pub extern "system" fn Java_app_linkcast_mobile_LinkCastNative_getStats<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> jstring {
    let st = state().lock().unwrap();
    let json = format!(
        "{{\"video_frames\":{},\"audio_frames\":{},\"bytes\":{},\"running\":{}}}",
        st.video_frames.load(Ordering::Relaxed),
        st.audio_frames.load(Ordering::Relaxed),
        st.bytes.load(Ordering::Relaxed),
        st.running.load(Ordering::Relaxed)
    );
    drop(st);

    match env.new_string(json) {
        Ok(s) => s.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// 判断是否正在推流。
#[no_mangle]
pub extern "system" fn Java_app_linkcast_mobile_LinkCastNative_isRunning(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    let st = state().lock().unwrap();
    if st.running.load(Ordering::Relaxed) {
        1
    } else {
        0
    }
}

/// 统计快照（供 commands 层读取真实数据）。
#[derive(Debug, Clone)]
pub struct BridgeStats {
    pub video_frames: u64,
    pub audio_frames: u64,
    pub bytes: u64,
    pub running: bool,
    /// 当前对端电脑的 IP（供移动端界面显示「正在推流 → 192.168.1.105」）。
    pub peer_ip: Option<String>,
    /// 链路延迟（毫秒，由保活线程的 Ping/Pong RTT 估算）。
    pub latency_ms: u32,
    /// 实时码率（kbps，由保底线程每秒差分计算）。
    pub bitrate_kbps: u32,
}

/// 取当前统计。未启动时返回 None。
pub fn stats_snapshot() -> Option<BridgeStats> {
    let st = state().lock().ok()?;
    Some(BridgeStats {
        video_frames: st.video_frames.load(Ordering::Relaxed),
        audio_frames: st.audio_frames.load(Ordering::Relaxed),
        bytes: st.bytes.load(Ordering::Relaxed),
        running: st.running.load(Ordering::Relaxed),
        peer_ip: st.peer.map(|a| a.ip().to_string()),
        latency_ms: LINK_LATENCY_MS.load(Ordering::Relaxed) as u32,
        bitrate_kbps: LINK_BITRATE_KBPS.load(Ordering::Relaxed) as u32,
    })
}

// ============================================================
// 下行音频：电脑声音 → 手机耳机/扬声器
// ============================================================

/// 下行接收线程是否在运行。
static DOWNLINK_RUNNING: AtomicBool = AtomicBool::new(false);

/// 下行已播放的 Opus 包数。
static DOWNLINK_PACKETS: AtomicU64 = AtomicU64::new(0);

/// 下行收到的字节数。
static DOWNLINK_BYTES: AtomicU64 = AtomicU64::new(0);

/// 下行 UDP 接收端口（电脑 → 手机）。
pub const MEDIA_PORT_DOWN: u16 = 47122;

/// 启动「电脑声音 → 手机」的接收线程。
///
/// # 数据流
///
/// ```text
/// 电脑 47122 ──UDP──▶ 本机绑定 47122
///   → 分片重组（MediaReceiver）
///   → SpeakerDown 帧
///   → Opus 解码 → PCM i16 48kHz 单声道
///   → AudioPlayer.write()（Kotlin AudioTrack）
///   → 手机耳机 / 扬声器
/// ```
///
/// # 为什么单独起线程
///
/// 接收和播放都是阻塞操作，不能放在 JNI 调用线程里。
/// 每次连接启动一次，`running` 标志控制退出。
fn start_speaker_downlink(host: String) {
    if DOWNLINK_RUNNING.swap(true, Ordering::SeqCst) {
        log::info!("下行音频接收已在运行，跳过");
        return;
    }

    // 向电脑的 47122 发一个「打洞」包，让电脑知道我们的地址。
    // 没有这一步，电脑端不知道往哪个端口回发。
    let punch_addr: SocketAddr = match format!("{host}:{MEDIA_PORT_DOWN}").parse() {
        Ok(a) => a,
        Err(e) => {
            log::error!("下行地址解析失败: {e}");
            DOWNLINK_RUNNING.store(false, Ordering::SeqCst);
            return;
        }
    };

    let handle = std::thread::Builder::new()
        .name("linkcast-downlink".into())
        .spawn(move || run_downlink(punch_addr));

    if let Err(e) = handle {
        log::error!("启动下行音频线程失败: {e}");
        DOWNLINK_RUNNING.store(false, Ordering::SeqCst);
    }
}

fn run_downlink(peer: SocketAddr) {
    let sock = match std::net::UdpSocket::bind(("0.0.0.0", MEDIA_PORT_DOWN)) {
        Ok(s) => s,
        Err(e) => {
            log::error!("下行端口 {MEDIA_PORT_DOWN} 绑定失败: {e}");
            DOWNLINK_RUNNING.store(false, Ordering::SeqCst);
            return;
        }
    };
    let _ = sock.set_read_timeout(Some(std::time::Duration::from_millis(200)));

    // 持续打洞，直到收到电脑的回应为止。
    //
    // 踩过的坑：原来只发 3 次（共 150ms）就停。但电脑端启动下行监听
    // 要等到协商完成之后，往往比握手慢几百毫秒——等它开始监听时，
    // 打洞早已发完，于是电脑永远不知道手机的地址，下行音频一包都发不出去。
    //
    // 现在由接收线程一边收一边补发打洞，直到真的收到数据为止。
    let _ = sock.send_to(b"LINKCAST_DOWNLINK_HELLO", peer);
    log::info!("下行音频已监听 UDP {MEDIA_PORT_DOWN}（已向 {peer} 发送打洞包）");

    let mut decoder = match linkcast_opus::AudioDecoder::new(linkcast_opus::SAMPLE_RATE) {
        Ok(d) => d,
        Err(e) => {
            log::error!("下行 Opus 解码器初始化失败: {e}");
            DOWNLINK_RUNNING.store(false, Ordering::SeqCst);
            return;
        }
    };

    let mut receiver = linkcast_transport::receiver::MediaReceiver::new();
    let mut buf = vec![0u8; 2048];
    let mut last_stats_log = std::time::Instant::now();
    let mut played: u64 = 0;
    let mut decode_fail: u64 = 0;

    // 打洞状态：在真正收到数据之前，每隔 500ms 补发一次。
    let mut got_any_data = false;
    let mut last_punch = std::time::Instant::now();

    while DOWNLINK_RUNNING.load(Ordering::SeqCst) {
        // 周期统计必须放在循环顶部：下面每个成功收到包的路径都以 `continue`
        // 结束（音频包约每 10ms 一个），放在循环末尾的话正常播放时永远执行不到，
        // 只有断流后 recv 超时才会打印一次 —— 排查时会误以为「没在播放」。
        if last_stats_log.elapsed().as_secs() >= 10 {
            let pkts = DOWNLINK_PACKETS.load(Ordering::Relaxed);
            let kb = DOWNLINK_BYTES.load(Ordering::Relaxed);
            log::info!(
                "下行音频：已播放 {pkts} 包 / 收到 {kb} 字节（本轮 {played} 帧，失败 {decode_fail}）"
            );
            last_stats_log = std::time::Instant::now();
        }

        // 还没收到任何数据时，持续补发打洞包，确保电脑端先启动监听也能收到。
        if !got_any_data && last_punch.elapsed().as_millis() >= 500 {
            let _ = sock.send_to(b"LINKCAST_DOWNLINK_HELLO", peer);
            last_punch = std::time::Instant::now();
        }

        match sock.recv_from(&mut buf) {
            Ok((n, _from)) => {
                if !got_any_data {
                    got_any_data = true;
                    log::info!("已收到电脑下行音频流（{n} 字节），打洞结束");
                }
                DOWNLINK_BYTES.fetch_add(n as u64, Ordering::Relaxed);

                // ============================================================
                // 音频走「快速路径」：不经过抖动缓冲
                // ============================================================
                //
                // # 为什么必须绕过 MediaReceiver
                //
                // MediaReceiver 是为**视频**设计的：它要把分片重组成整帧，
                // 并积累一段缓冲来吸收网络抖动。音频包本身只有 ~190 字节，
                // 一个 UDP 包就是一帧完整数据，不需要重组。
                //
                // 走 MediaReceiver 的代价是**多出一段排队延迟**：
                // 它要等到抖动窗口满足才吐帧，实测给下行音频带来
                // 几十到上百毫秒的额外延迟 —— 这是用户感觉「延迟高」的
                // 主要原因之一。
                //
                // 音频的特性也不同：丢一帧听不出来（Opus 解码器自带 PLC），
                // 而**延迟是致命的**。所以这里直接解析包头 + 解码 + 播放。
                if let Some((header, data_offset)) =
                    linkcast_transport::packet::FragmentHeader::decode(&buf[..n])
                {
                    if header.frame.media == linkcast_transport::packet::MediaKind::SpeakerDown {
                        // 扬声器开关关闭时不解码也不播放（Kotlin 侧播放器已停）。
                        if !crate::commands::current_features().speaker {
                            continue;
                        }
                        // ============================================================
                        // 只处理「完整的一帧」：fragment_count == 1
                        // ============================================================
                        //
                        // # 为什么必须检查 fragment_count
                        //
                        // 只有未分片的音频帧才能直接解码。如果某个 Opus 帧
                        // 大于 MTU 被拆成多片，只取第一片解码会得到噪声。
                        // 这类帧直接丢弃（Opus 解码器会自动做丢包隐藏）。
                        if header.frame.fragment_count == 1
                            && header.fragment_index == 0
                            && header.frame.flags & linkcast_transport::packet::flags::FEC == 0
                        {
                            // ============================================================
                            // 用 header.data_len 取 payload，不是 decode 的第二个返回值
                            // ============================================================
                            //
                            // # 踩过的坑：满屏杂音
                            //
                            // `FragmentHeader::decode` 返回的第二个值是
                            // **包头长度 `WIRE_LEN`（16）**，不是 payload 长度。
                            //
                            // 之前写成：
                            // ```rust
                            // let payload = &buf[WIRE_LEN..][..payload_len.min(...)];
                            // //                                    ↑ 一直是 16
                            // ```
                            // 于是每帧只取 16 字节送给 Opus 解码器。而一个 Opus 帧
                            // 通常有 190 字节 —— 拿 16 字节去解，出来就是刺耳噪声。
                            //
                            // 正确做法是用 `header.data_len`（包头里记录的负载长度）。
                            let start = data_offset;
                            let end = start + header.data_len as usize;
                            if end > n {
                                decode_fail += 1;
                            } else {
                                let payload = &buf[start..end];
                                match decoder.decode(payload) {
                                    Some(samples) => {
                                        // 记录「外放正在响」的时刻，供强回声抑制判断。
                                        // 阈值放到 120（约 -49 dBFS）：手机媒体音量调小后
                                        // 数字峰值可能只有几百，仍应触发半双工防回声；
                                        // 下行是纯数字 PCM，真正静音时接近全零，不会误触发。
                                        let peak = samples
                                            .iter()
                                            .map(|s| s.unsigned_abs())
                                            .max()
                                            .unwrap_or(0);
                                        if peak > 120 {
                                            DOWNLINK_LAST_LOUD_MS
                                                .store(now_ms(), Ordering::Relaxed);
                                        }
                                        played += 1;
                                        DOWNLINK_PACKETS.fetch_add(1, Ordering::Relaxed);
                                        let bytes =
                                            linkcast_audio::convert::i16_to_bytes(&samples);
                                        crate::jni_callback::call_play_audio(&bytes);
                                    }
                                    None => decode_fail += 1,
                                }
                            }
                        }
                    }
                    continue;
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                // 没那么快就到数据的时刻，顺便驱动一次抖动缓冲的 tick
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                receiver.tick(now, true);
            }
            Err(e) => {
                log::warn!("下行接收错误: {e}");
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }

    }

    log::info!("下行音频接收线程退出");
}

/// 停止下行接收。
pub fn stop_speaker_downlink() {
    DOWNLINK_RUNNING.store(false, Ordering::SeqCst);
}

/// 下行统计（供界面显示）。
pub fn downlink_stats() -> (u64, u64) {
    (
        DOWNLINK_PACKETS.load(Ordering::Relaxed),
        DOWNLINK_BYTES.load(Ordering::Relaxed),
    )
}

// ============================================================
// 局域网广播：让 PC 能自动发现本机
// ============================================================

use std::net::{Ipv4Addr, UdpSocket};

/// 广播线程是否在运行
static ANNOUNCE_RUNNING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 启动周期性广播。
///
/// # 为什么必须做这件事
///
/// 桌面端的「附近的手机」列表靠**接收 UDP 广播**填充。
/// 而手机端此前**从未实现广播** —— 于是 PC 的列表永远是空的，
/// 用户看到的是「明明在同一个 Wi-Fi，PC 上却找不到手机」。
///
/// 真机实测确认：`apps/mobile/src` 里没有任何 Discovery 相关代码。
///
/// # 广播内容
///
/// 用 `linkcast_core::discovery::DiscoveryPacket::Announce`，
/// 与桌面端完全一致，这样 PC 收到后能正确解析并显示设备名。
///
/// # 为什么用原始 UDP 而不是 Discovery 结构体
///
/// `Discovery` 是为 tokio 异步 socket 设计的，而手机端的 JNI 层
/// 用的是阻塞 std::net（避免与 Tauri 的 tokio 运行时冲突）。
/// 这里直接用 std::net 发同样的 JSON，效果一致。
pub fn start_announce(device_name: String, signaling_port: u16) {
    if ANNOUNCE_RUNNING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        log::info!("广播已在运行");
        return;
    }

    std::thread::Builder::new()
        .name("linkcast-announce".into())
        .spawn(move || {
            // 绑 0 端口即可：只发不收
            let sock = match UdpSocket::bind(("0.0.0.0", 0)) {
                Ok(s) => s,
                Err(e) => {
                    log::error!("广播 socket 创建失败: {e}");
                    ANNOUNCE_RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
                    return;
                }
            };
            let _ = sock.set_broadcast(true);

            // 构造设备信息：与桌面端握手时上报的一致
            let device = linkcast_core::protocol::DeviceInfo {
                id: local_device_id(),
                name: device_name,
                role: linkcast_core::protocol::Role::Phone,
                capabilities: linkcast_core::protocol::Capabilities::phone(),
                platform: "android".into(),
                app_version: env!("CARGO_PKG_VERSION").into(),
                protocol_version: linkcast_core::protocol::PROTOCOL_VERSION,
            };

            let packet = linkcast_core::discovery::DiscoveryPacket::Announce {
                device,
                signaling_port,
                requires_pairing: true,
                busy: false,
            };

            let payload = match serde_json::to_vec(&packet) {
                Ok(p) => p,
                Err(e) => {
                    log::error!("广播序列化失败: {e}");
                    ANNOUNCE_RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
                    return;
                }
            };

            log::info!("广播已启动：每 2 秒一次，目标 UDP {}", linkcast_core::discovery::DISCOVERY_PORT);

            // 组播地址 + 广播地址都发（路由器禁组播时走广播兜底）
            let multicast = SocketAddr::from((
                linkcast_core::discovery::MULTICAST_GROUP,
                linkcast_core::discovery::DISCOVERY_PORT,
            ));
            let broadcast = SocketAddr::from((
                Ipv4Addr::BROADCAST,
                linkcast_core::discovery::DISCOVERY_PORT,
            ));

            let mut count: u64 = 0;
            while ANNOUNCE_RUNNING.load(std::sync::atomic::Ordering::SeqCst) {
                let _ = sock.send_to(&payload, multicast);
                let _ = sock.send_to(&payload, broadcast);
                count += 1;
                if count % 15 == 1 {
                    log::info!("已发送 {count} 次广播");
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
            }

            log::info!("广播线程退出");
        })
        .ok();
}

/// 停止广播。
pub fn stop_announce() {
    ANNOUNCE_RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// 本机设备 ID。
///
/// # 数据来源优先顺序
///
/// 1. **Kotlin 提供的持久化 ID**（`filesDir/device_id`）—— 首选
/// 2. 进程内随机 —— 拿不到时保证同一次运行内稳定
///
/// # 为什么不能用 /data/local/tmp
///
/// 普通 App 对该目录无写权限，真机实测写入失败 ——
/// 结果每次启动都生成新 ID，PC 的「附近设备」里就会出现
/// 多台「同名不同 ID」的同一台手机。
///
/// Kotlin 侧用应用私有目录 `filesDir`，卸载前一直有效。
pub fn local_device_id() -> String {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

    ID.get_or_init(|| {
        // 1. 问 Kotlin 要持久化的 ID
        let (_, _, id) = crate::jni_callback::call_device_info();
        if !id.is_empty() && id != "phone-unknown" {
            return id;
        }

        // 2. 兜底：进程内随机
        format!(
            "phone-{:x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        )
    })
    .clone()
}

