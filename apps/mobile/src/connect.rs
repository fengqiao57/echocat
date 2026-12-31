//! 手机端连接实现（阻塞版，不依赖 tokio 运行时）
//!
//! # 为什么不用 tokio
//!
//! 最初的实现是在 JNI 函数里 `Builder::new_current_thread().block_on(...)`。
//! 这在 Android 上会导致 **SIGABRT 崩溃**：
//!
//! 1. Tauri 自身在后台已运行一个 tokio 运行时；
//! 2. JNI 函数由 Kotlin 的线程直接调用（不是 tokio 线程）；
//! 3. 在 JNI 里再建运行时并阻塞，会与 Tauri 的运行时产生线程池冲突，
//!    实测崩溃在 `tokio::runtime::blocking::pool` 的 spawn 路径上。
//!
//! 因此这里改用**纯 std 的阻塞 IO**：连接只发生一次，耗时 < 1 秒，
//! 用阻塞调用完全可接受，而且彻底避开运行时冲突。

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use linkcast_core::protocol::{
    AudioProfile, Capabilities, DeviceInfo, FeatureSet, Role, Signal, VideoProfile,
    SIGNALING_PORT,
};

/// 握手超时。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(6);

/// 心跳发送间隔。
///
/// # 为什么必须显式计时
///
/// 旧的保活循环是「发 Ping → 阻塞读 → 收到 Pong → 立刻再发 Ping」：
/// 电脑端每次都会回 Pong，于是两端在毫秒级来回刷心跳，白白占 CPU 与电量。
/// 这里改成按时间发送：每 10 秒一次，中间用短超时读循环等待对端消息/断开。
const PING_INTERVAL: Duration = Duration::from_secs(5);

/// 心跳循环里读信令的超时。短超时保证电脑端断开能在一秒内被发现。
const SIGNAL_READ_TICK: Duration = Duration::from_millis(500);

/// 向电脑上报运行统计的间隔。
///
/// 电脑端界面上的「延迟 / 帧率 / 码率」不是它自己猜的，而是靠这条信令：
/// 手机每秒发一次 `Signal::Stats`，电脑据此刷新显示。
/// 之前没有这条，电脑端明明在收流，界面却永远是「—」。
const STATS_INTERVAL: Duration = Duration::from_secs(1);

/// 当前 Unix 毫秒时间戳。
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 读取媒体发送端累计值（视频帧 / 音频包 / 字节数）。
///
/// 非 Android 平台（主机单测）没有 JNI 桥，返回全 0，统计自然为 0。
fn sender_counters() -> (u64, u64, u64) {
    #[cfg(target_os = "android")]
    {
        if let Some(s) = crate::jni_bridge::stats_snapshot() {
            return (s.video_frames, s.audio_frames, s.bytes);
        }
    }
    (0, 0, 0)
}

/// 当前信令连接（用于在断开时主动关闭 TCP）。
static SIGNALING: Mutex<Option<TcpStream>> = Mutex::new(None);

/// 连接代次：每建立一次新的信令连接递增，用于让旧保活线程失效。
static CONN_GEN: AtomicU64 = AtomicU64::new(0);

/// 最近一次由本机主动关闭的信令连接代次。
static LOCAL_CLOSE_GEN: AtomicU64 = AtomicU64::new(0);

/// 当前信令连接的共享写端（保活线程 / 方向更新线程共用，互斥写入整行 JSON）。
static SIGNAL_WRITER: Mutex<Option<(u64, Arc<Mutex<TcpStream>>)>> = Mutex::new(None);

/// 画面方向更新队列（由 Kotlin 方向回调写入，独立线程发送到电脑）。
static ORIENTATION_TX: Mutex<Option<(u64, std::sync::mpsc::Sender<(u32, bool)>)>> =
    Mutex::new(None);

/// 对端电脑是否支持 `VideoOrientation` 信令（0.1.6 及以上）。
///
/// 旧版电脑的 Signal 枚举没有该变体，收到会解析失败并断开连接；
/// 因此对旧版电脑静默跳过方向更新，兼容旧版。
static PEER_SUPPORTS_ORIENTATION: AtomicBool = AtomicBool::new(false);

/// 判断电脑端版本号是否支持画面方向信令（>= 0.1.6）。
fn version_supports_orientation(version: &str) -> bool {
    let mut it = version.trim().trim_start_matches('v').split('.');
    let major: u32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor: u32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let patch: u32 = it
        .next()
        .and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (major, minor, patch) >= (0, 1, 6)
}

/// 在推流中上报画面方向变化（顺时针角度 + 旋转后水平镜像）。
///
/// 发送在独立线程完成，不阻塞相机回调 / 主线程；同一时刻多次更新会合并为最新一条。
pub fn send_orientation(rotation: u32, mirror: bool) {
    let r = rotation % 360;
    if r % 90 != 0 {
        return;
    }
    if !PEER_SUPPORTS_ORIENTATION.load(Ordering::SeqCst) {
        return;
    }
    let entry = ORIENTATION_TX.lock().ok().and_then(|g| g.clone());
    let Some((gen, tx)) = entry else {
        return;
    };
    if CONN_GEN.load(Ordering::SeqCst) != gen {
        return;
    }
    if tx.send((r, mirror)).is_err() {
        log::debug!("方向发送队列已关闭，忽略本次方向更新");
    }
}

/// 主动关闭当前信令连接（幂等）。
///
/// 关闭后电脑端的信令循环会立刻读到 EOF，进入断开收尾；
/// 本机保活线程也会退出，并因为「本机主动关闭」而不再重复触发停止流程。
pub fn shutdown_signaling() {
    let gen = CONN_GEN.load(Ordering::SeqCst);
    LOCAL_CLOSE_GEN.store(gen, Ordering::SeqCst);
    let stream = SIGNALING.lock().ok().and_then(|mut g| g.take());
    if let Some(s) = stream {
        let _ = s.shutdown(Shutdown::Both);
    }
    if let Ok(mut g) = ORIENTATION_TX.lock() {
        *g = None;
    }
    if let Ok(mut g) = SIGNAL_WRITER.lock() {
        *g = None;
    }
}

/// 连接结果。
pub struct ConnectResult {
    pub video: VideoProfile,
    pub features: FeatureSet,
}

/// 错误码（与 Kotlin 侧约定一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectError {
    InvalidArgs = -1,
    TcpFailed = -2,
    HandshakeFailed = -3,
    PairingRejected = -4,
    NegotiateFailed = -5,
}

impl ConnectError {
    pub fn code(self) -> i32 {
        self as i32
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::InvalidArgs => "参数无效，请检查配对码",
            Self::TcpFailed => "无法连接电脑，请确认在同一 Wi-Fi，或用数据线连接并开启 USB 网络共享",
            Self::HandshakeFailed => "握手超时，请重试",
            Self::PairingRejected => "配对码错误，请重新输入",
            Self::NegotiateFailed => "参数协商失败",
        }
    }
}

/// 同步连接并完成握手协商。
pub fn connect_blocking(host: &str, code: &str) -> Result<ConnectResult, ConnectError> {
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return Err(ConnectError::InvalidArgs);
    }
    if host.trim().is_empty() {
        return Err(ConnectError::InvalidArgs);
    }

    let addr = format!("{host}:{SIGNALING_PORT}").parse::<std::net::SocketAddr>().ok();
    let addr = match addr {
        Some(a) => a,
        None => return Err(ConnectError::InvalidArgs),
    };

    // 1. TCP 连接
    //
    // 每个阶段的失败都单独打日志：没有这些日志时，上层只能看到统一的
    // 「握手超时」，无法区分是端口不通、对端没回 Welcome 还是响应格式不对。
    let stage_start = Instant::now();
    log::info!("连接电脑 {addr}，配对码 {code}");
    let stream = TcpStream::connect_timeout(&addr, HANDSHAKE_TIMEOUT)
        .map_err(|e| {
            log::error!(
                "连接 {addr} 失败（耗时 {}ms）: {e}",
                stage_start.elapsed().as_millis()
            );
            ConnectError::TcpFailed
        })?;
    log::info!(
        "TCP 已连接 {addr}（{}ms），开始握手",
        stage_start.elapsed().as_millis()
    );

    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT));

    let mut writer = stream.try_clone().map_err(|e| {
        log::error!("复制信令写句柄失败: {e}");
        ConnectError::TcpFailed
    })?;
    let mut reader = BufReader::new(stream);
    // 保留一个原始句柄用于握手后转入后台保活线程
    let keepalive = writer.try_clone().map_err(|e| {
        log::error!("复制信令保活句柄失败: {e}");
        ConnectError::TcpFailed
    })?;

    // 记录配对码：PC 主动连接时回连要用同一个
    crate::jni_callback::set_last_pairing_code(code);

    // 2. Hello
    //
    // 设备信息必须与广播里用的**完全一致**（同 id、同 name），
    // 否则 PC 会把它当成两台设备：
    //   广播登记 → id=phone-xxx
    //   握手登记 → id=随机 UUID
    // 界面上就会出现「2 台在线」，实际是同一台手机。
    let phone = linkcast_core::protocol::DeviceInfo {
        id: crate::jni_bridge::local_device_id(),
        name: crate::jni_callback::device_name(),
        role: Role::Phone,
        capabilities: Capabilities::phone(),
        platform: "android".into(),
        app_version: env!("CARGO_PKG_VERSION").into(),
        protocol_version: linkcast_core::protocol::PROTOCOL_VERSION,
    };
    send(
        &mut writer,
        &Signal::Hello {
            device: phone,
            pairing_code: code.to_string(),
        },
        "Hello",
    )?;

    // 3. Welcome
    PEER_SUPPORTS_ORIENTATION.store(false, Ordering::SeqCst);
    match recv(&mut reader, "Welcome")? {
        Signal::Welcome { device, paired, reason } => {
            if !paired {
                log::error!("配对被拒绝: {:?}", reason);
                return Err(ConnectError::PairingRejected);
            }
            let supports = version_supports_orientation(&device.app_version);
            PEER_SUPPORTS_ORIENTATION.store(supports, Ordering::SeqCst);
            log::info!(
                "电脑端版本 {}，{}画面方向信令",
                device.app_version,
                if supports { "支持" } else { "不支持（旧版，跳过方向更新）" }
            );
        }
        other => {
            log::error!("未预期响应: {other:?}");
            return Err(ConnectError::HandshakeFailed);
        }
    }

    // 4. 协商
    let video = VideoProfile::default();
    let features = FeatureSet::all();
    send(
        &mut writer,
        &Signal::Negotiate {
            video: video.clone(),
            audio: AudioProfile::default(),
            features: features.clone(),
        },
        "Negotiate",
    )?;

    let (final_video, final_features) = match recv(&mut reader, "Negotiated")? {
        Signal::Negotiated { video, features, .. } => (video, features),
        Signal::Error { message, .. } => {
            log::error!("协商失败: {message}");
            return Err(ConnectError::NegotiateFailed);
        }
        other => {
            log::error!("未预期协商响应: {other:?}");
            return Err(ConnectError::NegotiateFailed);
        }
    };

    // 5. Start
    send(&mut writer, &Signal::Start, "Start")?;
    log::info!(
        "握手完成（总耗时 {}ms）：{}x{}@{}fps",
        stage_start.elapsed().as_millis(),
        final_video.width,
        final_video.height,
        final_video.fps
    );

    // 注意：**必须保持 TCP 连接存活**。
    //
    // 桌面端的 run_negotiation_loop 会在 sig.recv() 上等待后续消息，
    // 一旦 TCP 关闭就判定「手机端连接中断」并停掉整个媒体管线。
    //
    // 把 writer 与 reader 一起交给后台线程：
    //   - 每 10 秒发 Ping 保持连接活跃（不是收到 Pong 就立刻再发）
    //   - 读到电脑端的 Bye 或连接关闭时，停止本机采集/播放
    //
    // 保活线程持有 keepalive 流；另外克隆一份放进全局槽位，
    // 供本机断开时 shutdown_signaling() 立刻关闭 TCP。
    let gen = CONN_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let signal_stream = keepalive
        .try_clone()
        .map_err(|_| ConnectError::TcpFailed)?;
    {
        if let Ok(mut g) = SIGNALING.lock() {
            if let Some(old) = g.replace(signal_stream) {
                let _ = old.shutdown(Shutdown::Both);
            }
        }
    }
    let _ = keepalive.set_read_timeout(Some(SIGNAL_READ_TICK));
    // 写超时放宽到 20 秒：原来继承握手阶段的 6 秒，息屏 / Wi-Fi 省电导致
    // 短暂卡顿就会被当成「发送失败」直接断开整条连接。
    let _ = writer.set_write_timeout(Some(Duration::from_secs(20)));

    // 共享写端：保活线程与方向线程通过同一个互斥锁逐行写入，避免两条 JSON 交错。
    let writer = Arc::new(Mutex::new(writer));
    if let Ok(mut g) = SIGNAL_WRITER.lock() {
        *g = Some((gen, writer.clone()));
    }
    let (orient_tx, orient_rx) = std::sync::mpsc::channel::<(u32, bool)>();
    if let Ok(mut g) = ORIENTATION_TX.lock() {
        *g = Some((gen, orient_tx));
    }
    {
        let orient_writer = writer.clone();
        let spawn = std::thread::Builder::new()
            .name("linkcast-orientation".into())
            .spawn(move || {
                while let Ok(first) = orient_rx.recv() {
                    let mut latest = first;
                    while let Ok(v) = orient_rx.try_recv() {
                        latest = v;
                    }
                    let (rotation, mirror) = latest;
                    let signal = Signal::VideoOrientation { rotation, mirror };
                    let Ok(mut bytes) = serde_json::to_vec(&signal) else {
                        continue;
                    };
                    bytes.push(b'\n');
                    let mut stream = match orient_writer.lock() {
                        Ok(s) => s,
                        Err(_) => break,
                    };
                    if let Err(e) = stream.write_all(&bytes).and_then(|_| stream.flush()) {
                        log::warn!("发送画面方向失败: {e}");
                        break;
                    }
                    log::info!("已上报画面方向: 顺时针 {rotation}°, 镜像={mirror}");
                }
            });
        if let Err(e) = spawn {
            log::warn!("创建画面方向发送线程失败: {e}");
        }
    }

    std::thread::spawn(move || {
        let mut reader = BufReader::new(keepalive);
        // 持久化的半行缓冲：读超时打断时，已经读到的半行不能丢，
        // 否则后续字节错位会导致心跳/断开消息解析失败。
        let mut read_buf: Vec<u8> = Vec::with_capacity(256);
        let mut next_ping = Instant::now();

        // 统计上报：以累计值差分算帧率/码率，以心跳 RTT 的一半估算延迟。
        let mut next_stats = Instant::now() + STATS_INTERVAL;
        let mut last_sample = Instant::now();
        let mut prev_counters = (0u64, 0u64, 0u64);
        let mut rtt_ms: Option<u64> = None;
        let mut write_fail_streak = 0u32;

        // 写一帧 JSON 行；把「超时」与「真正断线」分开返回。
        let send_signal = |signal: &Signal| -> std::io::Result<()> {
            let mut bytes = serde_json::to_vec(signal)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            bytes.push(b'\n');
            let mut w = writer.lock().map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::Other, "信令写端锁已失效")
            })?;
            w.write_all(&bytes)?;
            w.flush()
        };

        loop {
            let now = Instant::now();

            // 到点才发心跳：避免「收到 Pong 立刻再发 Ping」形成消息风暴
            if now >= next_ping {
                let ping = Signal::Ping { ts: now_ms() };
                match send_signal(&ping) {
                    Ok(()) => write_fail_streak = 0,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        write_fail_streak += 1;
                        log::warn!("心跳发送超时（第 {write_fail_streak} 次），继续重试");
                        if write_fail_streak >= 3 {
                            log::warn!("心跳连续发送超时，信令连接已断开");
                            break;
                        }
                    }
                    Err(e) => {
                        log::warn!("心跳发送失败，信令连接已断开: {e}");
                        break;
                    }
                }
                next_ping = now + PING_INTERVAL;
            }

            // 每秒上报一次真实推流统计（帧率 / 码率 / 延迟）
            if now >= next_stats {
                let elapsed = now.duration_since(last_sample).as_secs_f64().max(0.05);
                let counters = sender_counters();
                let d_video = counters.0.saturating_sub(prev_counters.0);
                let d_bytes = counters.2.saturating_sub(prev_counters.2);
                prev_counters = counters;
                last_sample = now;

                let fps = (d_video as f64 / elapsed).round() as u32;
                let bitrate = (d_bytes as f64 * 8.0 / elapsed).round() as u32;
                // 单程延迟 ≈ 往返心跳的一半（局域网通常 1~3ms）
                let latency_ms = rtt_ms.map(|r| (r / 2) as u32).unwrap_or(0);
                crate::jni_bridge::record_link_stats(
                    latency_ms,
                    ((bitrate as u64 + 500) / 1000) as u32,
                );
                let stats = Signal::Stats {
                    latency_ms,
                    bitrate,
                    fps,
                    dropped_frames: 0,
                    thermal_level: 0,
                };
                match send_signal(&stats) {
                    Ok(()) => write_fail_streak = 0,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        write_fail_streak += 1;
                        log::warn!("统计发送超时（第 {write_fail_streak} 次），继续重试");
                        if write_fail_streak >= 3 {
                            log::warn!("统计连续发送超时，信令连接已断开");
                            break;
                        }
                    }
                    Err(e) => {
                        log::warn!("统计发送失败，信令连接已断开: {e}");
                        break;
                    }
                }
                next_stats = now + STATS_INTERVAL;
            }

            // 短超时读一条：既等 Pong，也及时发现电脑端发来的 Bye / 关闭。
            // read_until 把数据追加到持久 read_buf；超时不会丢掉已读到的半行。
            match reader.read_until(b'\n', &mut read_buf) {
                Ok(0) => {
                    log::info!("对端关闭了信令连接");
                    break;
                }
                Ok(_) => {
                    let parsed = std::str::from_utf8(&read_buf)
                        .ok()
                        .and_then(|s| serde_json::from_str::<Signal>(s.trim()).ok());
                    read_buf.clear();
                    match parsed {
                        // 电脑端主动断开：不必等 TCP 关闭，立刻收尾
                        Some(Signal::Bye { reason }) => {
                            log::info!("电脑端已断开: {reason}");
                            break;
                        }
                        // 心跳回声：用发出时的时间戳算 RTT
                        Some(Signal::Pong { ts }) => {
                            let now = now_ms();
                            if now >= ts && now - ts < 5_000 {
                                rtt_ms = Some(now - ts);
                            }
                        }
                        // 电脑端主动探活时也回 Pong，别让对方超时
                        Some(Signal::Ping { ts }) => {
                            let _ = send_signal(&Signal::Pong { ts });
                        }
                        _ => {}
                    }
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    // 读超时是正常的：回到循环头检查是否该发下一次心跳
                }
                Err(e) => {
                    log::warn!("信令读取出错: {e}");
                    break;
                }
            }
        }

        // 只有「不是本机主动关闭」且仍是当前连接时，才代表电脑端异常/主动断开。
        //
        // 本机点「断开」时 stopMedia 已经清过状态；这里再调一次会出现
        // Kotlin 侧并发 stop 同一个采集器的风险，所以必须区分来源。
        let is_current = CONN_GEN.load(Ordering::SeqCst) == gen;
        let is_local_close = LOCAL_CLOSE_GEN.load(Ordering::SeqCst) == gen;
        if is_current {
            // 清掉本连接的全局写端 / 方向队列：
            // 方向线程因发送端被丢弃而退出，新连接会重新注册。
            if let Ok(mut g) = ORIENTATION_TX.lock() {
                if g.as_ref().map(|(g, _)| *g) == Some(gen) {
                    *g = None;
                }
            }
            if let Ok(mut g) = SIGNAL_WRITER.lock() {
                if g.as_ref().map(|(g, _)| *g) == Some(gen) {
                    *g = None;
                }
            }
        }
        if is_current && !is_local_close {
            log::info!("电脑端已断开，停止采集与播放");
            crate::jni_callback::call_stop();
            crate::commands::mark_disconnected();
        }
        log::info!("信令保活线程退出");
    });

    Ok(ConnectResult {
        video: final_video,
        features: final_features,
    })
}

fn send(w: &mut TcpStream, signal: &Signal, stage: &str) -> Result<(), ConnectError> {
    let mut line = serde_json::to_vec(signal).map_err(|e| {
        log::error!("握手阶段「{stage}」序列化失败: {e}");
        ConnectError::HandshakeFailed
    })?;
    line.push(b'\n');
    w.write_all(&line).map_err(|e| {
        log::error!("握手阶段「{stage}」发送失败: {e}");
        ConnectError::HandshakeFailed
    })?;
    w.flush().map_err(|e| {
        log::error!("握手阶段「{stage}」刷新失败: {e}");
        ConnectError::HandshakeFailed
    })
}

fn recv(r: &mut BufReader<TcpStream>, stage: &str) -> Result<Signal, ConnectError> {
    let mut line = String::new();
    let n = r.read_line(&mut line).map_err(|e| {
        log::error!("握手阶段「{stage}」等待响应失败: {e}");
        ConnectError::HandshakeFailed
    })?;
    if n == 0 {
        log::error!("握手阶段「{stage}」对端已关闭连接（EOF）");
        return Err(ConnectError::HandshakeFailed);
    }
    serde_json::from_str(line.trim()).map_err(|e| {
        log::error!("握手阶段「{stage}」响应解析失败: {e}（原文: {}）", line.trim());
        ConnectError::HandshakeFailed
    })
}
