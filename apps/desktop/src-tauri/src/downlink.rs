// ============================================================
// 下行音频发送：电脑系统声音 → 手机
// ============================================================
//
// 这是「手机当电脑扬声器」的发送端。
//
// # 数据流
//
// ```text
// WASAPI Loopback 采集默认播放设备
//   → 转 16bit 单声道 48kHz（speaker::start 内部完成）
//   → 20ms 一帧（960 采样）
//   → Opus 编码（约 190 字节）
//   → MediaSender 打包头
//   → UDP 发到 手机:47122
// ```
//
// # 与上行方向的关系
//
// 上行（手机麦克风 → 电脑）走 47121，下行走 47122，互不干扰。
// 手机连上后会主动往 47122 发一个 HELLO 包做「打洞」，
// 我们从那个包拿到它的源地址，之后就往那儿发。
//
// # 为什么用 std::net 而不是 tokio
//
// 这里在独立线程里跑阻塞 IO，与手机端的做法一致。
// 混用 tokio 的异步 socket 会引入不必要的复杂度，
// 而且本模块的生命周期完全由连接控制，不需要 async 调度。

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use linkcast_transport::packet::MediaKind;
use linkcast_transport::sender::MediaSender;

/// 下行端口（电脑 → 手机）。
pub const MEDIA_PORT_DOWN: u16 = 47122;

/// 下行发送统计。
#[derive(Debug, Clone, Copy, Default)]
pub struct DownlinkStats {
    /// 采集到的音频块数
    pub captured: u64,
    /// 编码并发送的帧数
    pub frames_sent: u64,
    /// 发送的字节数
    pub bytes_sent: u64,
    /// 是否已经知道手机地址
    pub peer_known: bool,
}

/// 下行音频发送器。
pub struct SpeakerDownlink {
    socket: Arc<UdpSocket>,
    source: Option<crate::speaker::SpeakerSource>,
    running: Arc<AtomicBool>,
    frames: Arc<AtomicU64>,
    bytes: Arc<AtomicU64>,
    /// 手机地址（收到打洞包后才有值）
    peer: Arc<std::sync::Mutex<Option<SocketAddr>>>,
}

impl SpeakerDownlink {
    /// 启动下行发送。
    ///
    /// 绑定 47122 等待手机打洞；一旦知道手机地址，
    /// 就开始把采集到的系统声音编码发送过去。
    pub fn start() -> Option<Self> {
        // SO_REUSEADDR：允许快速重连时立即重新绑定端口。
        //
        // 踩过的坑：第二次连接时 47122 还被上一次的 socket 占着
        // （Windows 的 UDP 端口在关闭后仍会短暂处于占用状态），
        // 直接 bind 会报 os error 10048，导致下行彻底不工作。
        let socket = match bind_reusable(MEDIA_PORT_DOWN) {
            Ok(s) => s,
            Err(e) => {
                log::error!("下行端口 {MEDIA_PORT_DOWN} 绑定失败: {e}");
                return None;
            }
        };
        let _ = socket.set_read_timeout(Some(std::time::Duration::from_millis(100)));

        let socket = Arc::new(socket);
        let running = Arc::new(AtomicBool::new(true));
        let frames = Arc::new(AtomicU64::new(0));
        let bytes = Arc::new(AtomicU64::new(0));
        let peer: Arc<std::sync::Mutex<Option<SocketAddr>>> =
            Arc::new(std::sync::Mutex::new(None));

        // ---- 打洞等待线程 ----
        //
        // 手机连上后会给本机 47122 发 HELLO。收到后记录它的地址，
        // 之后所有下行数据都发往这个地址。
        {
            let sock = socket.clone();
            let peer = peer.clone();
            let running = running.clone();
            std::thread::Builder::new()
                .name("linkcast-downlink-hole".into())
                .spawn(move || {
                    let mut buf = [0u8; 256];
                    let mut announced = false;
                    while running.load(Ordering::Relaxed) {
                        match sock.recv_from(&mut buf) {
                            Ok((n, from)) => {
                                // 无论内容是什么，先记住来源地址
                                let mut p = peer.lock().unwrap();
                                let is_new = p.is_none();
                                if is_new {
                                    *p = Some(from);
                                }
                                drop(p);

                                if is_new {
                                    log::info!("下行音频已锁定手机地址: {from}");
                                    // 回一个包，让手机知道链路已通，停止打洞
                                    let _ = sock.send_to(b"LINKCAST_DOWNLINK_ACK", from);
                                }

                                if !announced && n > 0 {
                                    announced = true;
                                    log::info!("收到手机的打洞包（{} 字节）", n);
                                }
                            }
                            Err(e)
                                if e.kind() == std::io::ErrorKind::WouldBlock
                                    || e.kind() == std::io::ErrorKind::TimedOut =>
                            {
                                continue;
                            }
                            Err(e) => {
                                log::warn!("下行打洞接收错误: {e}");
                                std::thread::sleep(std::time::Duration::from_millis(50));
                            }
                        }
                    }
                })
                .ok()?;
        }

        // ---- 采集 + 编码 + 发送 ----
        let sock_for_send = socket.clone();
        let peer_for_send = peer.clone();
        let frames_for_send = frames.clone();
        let bytes_for_send = bytes.clone();
        let running_for_send = running.clone();

        // Opus 编码器与分片器都放在线程本地：
        // libopus 的 Encoder 不是 Sync，不能跨线程共享；
        // thread_local 保证每个采集线程各有一份。
        thread_local! {
            static ENCODER: std::cell::RefCell<Option<linkcast_opus::AudioEncoder>> =
                const { std::cell::RefCell::new(None) };
            static SENDER: std::cell::RefCell<MediaSender> =
                std::cell::RefCell::new(MediaSender::new());
        }

        let source = crate::speaker::start(Box::new(move |frame_pcm: Vec<i16>| {
            if !running_for_send.load(Ordering::Relaxed) {
                return;
            }

            // 还没收到手机打洞包时，不要发（发了也不知道往哪发）
            let target = match *peer_for_send.lock().unwrap() {
                Some(a) => a,
                None => return,
            };

            let payloads = ENCODER.with(|cell| {
                let mut slot = cell.borrow_mut();
                if slot.is_none() {
                    match linkcast_opus::AudioEncoder::new(linkcast_opus::SAMPLE_RATE) {
                        Ok(encoder) => {
                            log::info!("下行 Opus 编码器已就绪");
                            *slot = Some(encoder);
                        }
                        Err(e) => {
                            log::error!("下行 Opus 编码器初始化失败: {e}");
                            return Vec::new();
                        }
                    }
                }
                match slot.as_mut() {
                    Some(encoder) => encoder.encode(&frame_pcm),
                    None => Vec::new(),
                }
            });

            if payloads.is_empty() {
                return;
            }

            let mut total_bytes = 0usize;
            let mut sent_frames = 0u64;

            SENDER.with(|s| {
                let mut sender = s.borrow_mut();
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u32)
                    .unwrap_or(0);

                for p in &payloads {
                    let dg = sender.prepare_frame(MediaKind::SpeakerDown, ts, false, p);
                    for d in &dg {
                        if sock_for_send.send_to(d, target).is_ok() {
                            total_bytes += d.len();
                        }
                    }
                    sent_frames += 1;
                }
            });

            if total_bytes > 0 {
                bytes_for_send.fetch_add(total_bytes as u64, Ordering::Relaxed);
                frames_for_send.fetch_add(sent_frames, Ordering::Relaxed);
            }
        }))?;

        log::info!("系统声音下行已启动（监听 UDP {MEDIA_PORT_DOWN}，等待手机连接）");

        Some(Self {
            socket,
            source: Some(source),
            running,
            frames,
            bytes,
            peer,
        })
    }

    pub fn stats(&self) -> DownlinkStats {
        let captured = self
            .source
            .as_ref()
            .map(|s| s.stats().captured_chunks)
            .unwrap_or(0);
        DownlinkStats {
            captured,
            frames_sent: self.frames.load(Ordering::Relaxed),
            bytes_sent: self.bytes.load(Ordering::Relaxed),
            peer_known: self.peer.lock().map(|p| p.is_some()).unwrap_or(false),
        }
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(mut s) = self.source.take() {
            s.stop();
        }
        log::info!("系统声音下行已停止");
    }
}

impl Drop for SpeakerDownlink {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 绑定 UDP 端口，并开启 `SO_REUSEADDR`。
///
/// # 为什么需要它
///
/// 断线重连时，上一次的 socket 可能还没完全释放，直接 bind 会失败
/// （Windows: `os error 10048 每个套接字地址只允许使用一次`）。
/// 开启 SO_REUSEADDR 后可以立即重新绑定，避免「第二次连接没声音」。
#[cfg(windows)]
fn bind_reusable(port: u16) -> std::io::Result<UdpSocket> {
    use std::os::windows::io::FromRawSocket;

    extern "system" {
        fn socket(af: i32, ty: i32, proto: i32) -> usize;
        fn setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
        fn bind(s: usize, name: *const SockAddrIn, namelen: i32) -> i32;
        fn closesocket(s: usize) -> i32;
    }

    #[repr(C)]
    struct SockAddrIn {
        family: u16,
        port: u16,
        addr: u32,
        zero: [u8; 8],
    }

    const AF_INET: i32 = 2;
    const SOCK_DGRAM: i32 = 2;
    const IPPROTO_UDP: i32 = 17;
    const SOL_SOCKET: i32 = 0xFFFF;
    const SO_REUSEADDR: i32 = 0x0004;

    unsafe {
        let s = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
        if s == usize::MAX || s == 0 {
            return Err(std::io::Error::last_os_error());
        }

        let yes: i32 = 1;
        setsockopt(
            s,
            SOL_SOCKET,
            SO_REUSEADDR,
            &yes as *const i32 as *const u8,
            std::mem::size_of::<i32>() as i32,
        );

        let addr = SockAddrIn {
            family: AF_INET as u16,
            port: port.to_be(),
            addr: 0, // INADDR_ANY
            zero: [0; 8],
        };

        if bind(s, &addr, std::mem::size_of::<SockAddrIn>() as i32) != 0 {
            let e = std::io::Error::last_os_error();
            closesocket(s);
            return Err(e);
        }

        Ok(UdpSocket::from_raw_socket(s as std::os::windows::io::RawSocket))
    }
}

#[cfg(not(windows))]
fn bind_reusable(port: u16) -> std::io::Result<UdpSocket> {
    UdpSocket::bind(("0.0.0.0", port))
}
