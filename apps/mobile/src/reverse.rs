
// ============================================================
// 反向连接：接受 PC 主动连接
// ============================================================
//
// # 背景
//
// 原架构是「手机主动连 PC」，PC 的「附近设备」列表只能看不能用。
// 用户期望：PC 点手机卡片 → 手机弹窗确认 → 连上。
//
// # 流程
//
// ```text
// PC 点手机 → PC 连 手机:47130 → 发 ConnectRequest
//    → 手机弹窗（显示 PC 名 + 配对码）
//    → 用户点「允许」
//    → 手机回 ConnectAccepted（带上自己的 DeviceInfo）
//    → PC 收到后进入协商（复用已有 session 流程）
//    → 手机随后按正常流程连回 PC:47120 推流
// ```
//
// # 为什么手机还要「连回去」
//
// 推流的媒体链路（相机、麦克风、UDP 发送）全部建立在
// 「手机作为客户端」这条路径上。为了不改动这套已验证的逻辑，
// 确认后直接调用现有的 `connect_blocking` 连回 PC，
// 这样两条路径共用同一份采集代码。

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// 手机端反向监听端口。
pub const REVERSE_PORT: u16 = 47130;

static LISTEN_RUNNING: AtomicBool = AtomicBool::new(false);

/// 是否已有连接请求正在等待用户确认。
///
/// # 为什么必须串行化
///
/// 每个请求在独立线程里等用户点「允许/拒绝」，`PENDING` 与
/// `CONNECT_DECISION` 都是全局单槽。若允许第二个请求并发进入：
///   - 后到的请求会覆盖 `PENDING` 与配对码；
///   - 用户点一次「允许」可能被另一个线程取走；
///   - 前一个请求超时时还会把后一个弹窗撤回。
/// 因此同一时刻只处理一个请求，其余直接回 `ConnectRejected`。
static REQUEST_BUSY: AtomicBool = AtomicBool::new(false);

/// 离开请求处理函数时自动释放 `REQUEST_BUSY`。
struct BusyGuard;
impl Drop for BusyGuard {
    fn drop(&mut self) {
        REQUEST_BUSY.store(false, Ordering::SeqCst);
    }
}

/// 待确认的连接请求（由监听线程写入，UI 读取）。
static PENDING: Mutex<Option<PendingConnect>> = Mutex::new(None);

/// 一个待确认的请求。
#[derive(Debug, Clone)]
pub struct PendingConnect {
    /// PC 的设备名
    pub device_name: String,
    /// PC 的 IP
    pub peer_ip: String,
    /// 本次连接的配对码
    pub pairing_code: String,
}

/// 启动反向监听。
pub fn start_reverse_listener() {
    if LISTEN_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }

    std::thread::Builder::new()
        .name("linkcast-reverse".into())
        .spawn(move || {
            let listener = match TcpListener::bind(("0.0.0.0", REVERSE_PORT)) {
                Ok(l) => l,
                Err(e) => {
                    log::error!("反向监听端口 {REVERSE_PORT} 绑定失败: {e}");
                    LISTEN_RUNNING.store(false, Ordering::SeqCst);
                    return;
                }
            };
            log::info!("反向监听已启动：端口 {REVERSE_PORT}");

            for stream in listener.incoming() {
                if !LISTEN_RUNNING.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(s) = stream {
                    std::thread::spawn(move || handle_incoming(s));
                }
            }
        })
        .ok();
}

fn handle_incoming(stream: TcpStream) {
    let peer_ip = stream
        .peer_addr()
        .map(|a: SocketAddr| a.ip().to_string())
        .unwrap_or_default();
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(60)));

    let reader_stream = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let mut reader = BufReader::new(reader_stream);
    let mut writer = stream;

    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }

    let signal: linkcast_core::protocol::Signal = match serde_json::from_str(line.trim()) {
        Ok(s) => s,
        Err(e) => {
            log::warn!("反向报文解析失败: {e}");
            return;
        }
    };

    match signal {
        linkcast_core::protocol::Signal::ConnectRequest {
            device,
            pairing_code,
        } => {
            log::info!(
                "PC {} ({peer_ip}) 请求连接本机，配对码 {pairing_code}",
                device.name
            );

            // 同一时刻只处理一个请求：已有请求在等用户确认时，直接拒绝新请求，
            // 避免覆盖 PENDING / 配对码 / 用户决定。
            if REQUEST_BUSY.swap(true, Ordering::SeqCst) {
                log::warn!("已有连接请求正在等待确认，拒绝来自 {peer_ip} 的新请求");
                let _ = send_signal(
                    &mut writer,
                    &linkcast_core::protocol::Signal::ConnectRejected {
                        reason: "手机正在处理另一个连接请求，请稍后重试".into(),
                    },
                );
                return;
            }
            // 之后任何一个 return 都会通过 Drop 释放 REQUEST_BUSY
            let _busy_guard = BusyGuard;

            // 清掉上一次请求可能残留的决定（例如弹窗被系统关掉后用户又点了按钮）
            let _ = crate::jni_callback::take_connect_decision();

            // 记下配对码：用户点「允许」后回连时必须用同一个，
            // 否则 PC 端校验失败。
            crate::jni_callback::set_last_pairing_code(&pairing_code);

            // 记录，等用户确认
            if let Ok(mut g) = PENDING.lock() {
                *g = Some(PendingConnect {
                    device_name: device.name.clone(),
                    peer_ip: peer_ip.clone(),
                    pairing_code: pairing_code.clone(),
                });
            }

            // 通知 Kotlin 弹窗（带上配对码，让用户核对）
            crate::jni_callback::notify_connect_request(&device.name, &peer_ip, &pairing_code);

            // 等用户决定：最多 55 秒
            // （PC 端 CONFIRM_TIMEOUT 是 60 秒，留 5 秒余量）
            for _ in 0..550 {
                std::thread::sleep(std::time::Duration::from_millis(100));

                let decision = crate::jni_callback::take_connect_decision();
                match decision {
                    Some(true) => {
                        // 用户同意：回 ConnectAccepted
                        //
                        // # 必须检查写入结果
                        //
                        // 用户可能在弹窗上停了很久，期间 PC 端或系统
                        // 可能已回收这条 TCP 连接。此时 write_all 会失败，
                        // 但若不检查，日志里仍然显示「已同意」，
                        // 用户看到的现象就是「点了允许却连不上」。
                        // 这里必须区分「真的回过去了」和「对端已断开」。
                        let sent = send_signal(
                            &mut writer,
                            &linkcast_core::protocol::Signal::ConnectAccepted {
                                device: own_device(),
                            },
                        );

                        if !sent {
                            log::error!(
                                "回复 ConnectAccepted 失败：与 {peer_ip} 的连接已断开，\
                                 请重新在电脑端发起连接"
                            );
                            crate::jni_callback::toast("电脑已断开，请重新在电脑上点击连接");
                            if let Ok(mut g) = PENDING.lock() {
                                *g = None;
                            }
                            return;
                        }

                        log::info!("已同意 {peer_ip} 的连接请求");

                        // 清空待确认状态
                        if let Ok(mut g) = PENDING.lock() {
                            *g = None;
                        }

                        // 回连必须用「本次请求」的配对码：不要在线程里再读全局
                        // `last_pairing_code()`，它可能已被其他流程覆盖。
                        let reconnect_code = pairing_code.clone();
                        let reconnect_ip = peer_ip.clone();

                        // 回连 PC 建立正式会话（推流）
                        // 走和「手机主动连接」完全相同的启动路径：
                        // Kotlin 侧 StreamController.start 会先做 TCP 握手
                        // （LinkCastNative.connect → connect_blocking），
                        // 再启动摄像头、麦克风、下行播放器并置 isStreaming。
                        //
                        // # 踩过的坑：只调 connect_blocking 远远不够
                        //
                        // 最初这里直接调 `connect_blocking`，结果：
                        //   - PC 端握手成功、显示「开始推流」
                        //   - 手机端既没开相机/麦克风，界面也还停在「连接到电脑」
                        //   - 媒体管线一条数据都收不到
                        // 因为「握手」和「开始采集」本来就是两段。
                        //
                        // call_start 在独立线程里跑：握手 + 启动采集可能耗时数百毫秒，
                        // 不能阻塞反向监听线程（否则下一台电脑的请求接不进来）。
                        let spawn = std::thread::Builder::new()
                            .name("linkcast-reconnect".into())
                            .spawn(move || {
                                log::info!("回连线程启动：PC {reconnect_ip}，配对码 {reconnect_code}");
                                match crate::jni_callback::call_start_result(
                                    0,
                                    &reconnect_ip,
                                    &reconnect_code,
                                ) {
                                    Ok(()) => log::info!("回连 PC {reconnect_ip} 成功，采集已启动"),
                                    Err(e) => {
                                        log::error!(
                                            "回连失败（PC {reconnect_ip}）：{e}"
                                        );
                                        // Toast 不宜过长：截取前 60 个字符说明原因
                                        let short: String = e.chars().take(60).collect();
                                        crate::jni_callback::toast(&format!(
                                            "连接电脑失败：{short}"
                                        ));
                                    }
                                }
                            });
                        if let Err(e) = spawn {
                            log::error!("创建回连线程失败: {e}");
                            crate::jni_callback::toast("连接电脑失败：无法创建连接线程");
                        }
                        return;
                    }
                    Some(false) => {
                        let _ = send_signal(
                            &mut writer,
                            &linkcast_core::protocol::Signal::ConnectRejected {
                                reason: "用户拒绝".into(),
                            },
                        );
                        log::info!("已拒绝 {peer_ip} 的连接请求");
                        if let Ok(mut g) = PENDING.lock() {
                            *g = None;
                        }
                        return;
                    }
                    None => continue,
                }
            }

            // 超时
            let _ = send_signal(
                &mut writer,
                &linkcast_core::protocol::Signal::ConnectRejected {
                    reason: "用户未在时限内确认".into(),
                },
            );
            if let Ok(mut g) = PENDING.lock() {
                *g = None;
            }

            // 撤回手机上仍显示着的弹窗，并把状态置为「已超时」。
            //
            // 不撤的话，用户在这之后点「允许」什么都不会发生，
            // 只会看到「我点了允许但没连上」。
            crate::jni_callback::dismiss_connect_request("连接请求已超时");

            log::info!("{peer_ip} 的连接请求超时");
        }
        other => {
            log::debug!("反向连接收到未预期信令: {other:?}");
        }
    }
}

/// 发送一条信令，返回是否真的写出去了。
///
/// 单独抽出来是因为「写失败」在这一段有三处，而且每一处都需要
/// 不同的后续处理（提示重连 / 仅记录）。统一处理避免漏判。
fn send_signal(stream: &mut TcpStream, signal: &linkcast_core::protocol::Signal) -> bool {
    let Ok(json) = serde_json::to_string(signal) else {
        return false;
    };
    if stream.write_all(format!("{json}\n").as_bytes()).is_err() {
        return false;
    }
    stream.flush().is_ok()
}

/// 构造本机 DeviceInfo（与广播/握手保持一致）。
fn own_device() -> linkcast_core::protocol::DeviceInfo {
    linkcast_core::protocol::DeviceInfo {
        id: crate::jni_bridge::local_device_id(),
        name: crate::jni_callback::device_name(),
        role: linkcast_core::protocol::Role::Phone,
        capabilities: linkcast_core::protocol::Capabilities::phone(),
        platform: "android".into(),
        app_version: env!("CARGO_PKG_VERSION").into(),
        protocol_version: linkcast_core::protocol::PROTOCOL_VERSION,
    }
}

/// 是否有待确认的请求（UI 轮询用）。
pub fn has_pending() -> bool {
    PENDING.lock().map(|g| g.is_some()).unwrap_or(false)
}

/// 取出待确认请求（一次性，UI 显示用）。
pub fn take_pending() -> Option<PendingConnect> {
    PENDING.lock().ok().and_then(|mut g| g.clone())
}

/// 停止反向监听。
pub fn stop_reverse_listener() {
    LISTEN_RUNNING.store(false, Ordering::SeqCst);
}
