//! 后台服务：设备发现广播 + 信令监听
//!
//! PC 端起两个后台任务：
//! 1. **发现循环**：周期性广播自己的存在，接收手机的广播
//! 2. **信令监听**：接受手机主动发起的连接请求
//!
//! 两个任务共享同一个 `AppState`，任何变化通过事件推给前端。

use std::sync::Arc;
use std::time::Duration;

use tauri::{AppHandle, Emitter};

use linkcast_core::discovery::{Discovery, DiscoveryPacket};
use linkcast_core::protocol::{Capabilities, Role, Signal, SIGNALING_PORT};
use linkcast_core::signaling::{verify_pairing, PairingResult, RecvOutcome, Signaling};

use crate::state::{now_ms, AppEvent, AppState, DiscoveredPhone, SessionState};

/// 广播间隔。2 秒是「足够快被发现」与「省电」的平衡点。
const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(2);

/// 手机超过这么久没广播就认为离线。
///
/// # 为什么是 30 秒（原来 8 秒）
///
/// 手机端的心跳间隔是 10 秒。清理阈值必须**明显大于**心跳间隔，
/// 否则每次心跳到达前设备都会被误删，表现为「列表里的手机
/// 每隔几秒闪一下」或者「明明连着却看不到」。
///
/// 30 秒 = 3 个心跳周期，容忍两次连续丢包。
const PHONE_STALE_MS: u64 = 30_000;

/// 启动发现服务。
pub fn spawn_discovery(app: AppHandle, state: Arc<AppState>) -> anyhow::Result<()> {
    let device = state.device.clone();

    tauri::async_runtime::spawn(async move {
        let discovery = match Discovery::bind(device, SIGNALING_PORT).await {
            Ok(d) => d,
            Err(e) => {
                log::error!("发现服务启动失败: {e}");
                let _ = app.emit(
                    "linkcast://log",
                    AppEvent::Log {
                        level: "error".into(),
                        message: format!("局域网发现启动失败: {e}"),
                    },
                );
                return;
            }
        };

        log::info!("发现服务已启动，端口 {}", SIGNALING_PORT);

        let discovery = std::sync::Arc::new(discovery);

        // 任务 A：周期性广播
        let announce_state = state.clone();
        let announce_app = app.clone();
        let announce_discovery = discovery.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                let busy =
                    matches!(*announce_state.session.read().await, SessionState::Streaming { .. });
                if let Err(e) = announce_discovery.announce(true, busy).await {
                    log::warn!("广播失败: {e}");
                }
                let _ = &announce_app;
                tokio::time::sleep(ANNOUNCE_INTERVAL).await;
            }
        });

        // 任务 B：接收广播 + 清理过期设备 + 检测 USB 数据线网络共享（RNDIS）
        let recv_state = state.clone();
        tauri::async_runtime::spawn(async move {
            let mut prune_tick = tokio::time::interval(Duration::from_secs(2));
            let mut wired_tick = tokio::time::interval(Duration::from_secs(2));
            loop {
                tokio::select! {
                    result = discovery.recv() => {
                        match result {
                            Ok((addr, packet)) => {
                                handle_discovery(&recv_state, addr, packet).await;
                            }
                            Err(e) => log::warn!("接收发现报文失败: {e}"),
                        }
                    }
                    _ = prune_tick.tick() => {
                        recv_state.prune_stale_phones(PHONE_STALE_MS, now_ms()).await;
                    }
                    _ = wired_tick.tick() => {
                        // 网卡枚举是阻塞调用，放到阻塞线程池，避免卡住发现循环
                        let tether = tokio::task::spawn_blocking(crate::net::find_usb_tether)
                            .await
                            .unwrap_or(None);
                        recv_state.sync_wired_phone(tether).await;
                    }
                }
            }
        });
    });

    Ok(())
}

async fn handle_discovery(
    state: &Arc<AppState>,
    addr: std::net::SocketAddr,
    packet: DiscoveryPacket,
) {
    match packet {
        DiscoveryPacket::Announce {
            device,
            signaling_port,
            requires_pairing,
            busy,
        } => {
            // 先打一条日志：确认广播真的到达了。
            //
            // 排查「PC 找不到手机」时，第一个需要确认的事实是
            // **广播包有没有到达本机**。没有这条日志，就只能靠猜。
            log::info!(
                "收到设备广播: {} ({}) role={:?} from {}",
                device.name,
                device.id,
                device.role,
                addr
            );

            // 只关心手机
            if device.role != Role::Phone {
                log::debug!("忽略非手机设备: {:?}", device.role);
                return;
            }
            // 忽略自己（PC 不发 Announce 的 camera 能力，但双保险）
            if device.id == state.device.id {
                log::debug!("忽略自己");
                return;
            }
            // 版本不兼容的设备直接跳过，避免列表里出现连不上的设备
            if device.protocol_version != linkcast_core::protocol::PROTOCOL_VERSION {
                log::warn!(
                    "跳过版本不兼容的设备 {} ({} vs {})",
                    device.name,
                    device.protocol_version,
                    linkcast_core::protocol::PROTOCOL_VERSION
                );
                return;
            }

            let ip = addr.ip();
            // 手机端广播里的 busy 恒为 false；已配对、正在回连/传输的手机
            // 不能被一帧广播把 busy 覆盖掉（否则等待回连会误判超时）。
            let busy = busy || state.should_preserve_busy(&device.id).await;
            let addr_str = format!("{ip}:{signaling_port}");
            let wired = state.is_wired_address(&addr_str).await
                || crate::net::is_usb_tether_ip(&ip.to_string());
            let phone = DiscoveredPhone {
                address: addr_str,
                device: device.clone(),
                requires_pairing,
                busy,
                last_seen_ms: now_ms(),
                wired,
            };
            let name = device.name.clone();
            state.upsert_phone(phone).await;

            // 确认设备真的进了列表。
            //
            // 排查「广播收到了但界面不显示」时，必须能区分：
            //   ① 广播没到         → 这条日志不会出现
            //   ② 到了但没进列表    → 这条会出现，但界面仍空
            //   ③ 进了列表但前端没渲染 → 这条和界面不一致
            let total = state.phone_list().await.len();
            log::info!("已登记手机 {name}，当前列表共 {total} 台");
        }
        DiscoveryPacket::Query { role } => {
            // 有人在找手机/电脑，PC 不需要响应（PC 走周期广播）
            log::trace!("收到查询: {role:?}");
        }
    }
}

/// 启动信令监听：接受手机主动连入。
pub fn spawn_signaling_server(app: AppHandle, state: Arc<AppState>) -> anyhow::Result<()> {
    tauri::async_runtime::spawn(async move {
        let listener = match tokio::net::TcpListener::bind(("0.0.0.0", SIGNALING_PORT)).await {
            Ok(l) => l,
            Err(e) => {
                log::error!("信令端口 {SIGNALING_PORT} 绑定失败: {e}");
                let _ = app.emit(
                    "linkcast://log",
                    AppEvent::Log {
                        level: "error".into(),
                        message: format!("端口 {SIGNALING_PORT} 被占用或被防火墙阻止: {e}"),
                    },
                );
                return;
            }
        };

        log::info!("信令服务已监听 0.0.0.0:{SIGNALING_PORT}");

        loop {
            match listener.accept().await {
                Ok((stream, addr)) => {
                    log::info!("手机接入: {addr}");
                    state.note_attach_accept(&addr.to_string());
                    let st = state.clone();
                    let ap = app.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Err(e) = handle_incoming(ap.clone(), st.clone(), stream).await {
                            log::warn!("处理接入失败: {e}");
                            st.note_attach_result(&format!("接入握手中断：{e}"));
                            let _ = ap.emit(
                                "linkcast://log",
                                AppEvent::Log {
                                    level: "warn".into(),
                                    message: format!("来自 {addr} 的连接失败: {e}"),
                                },
                            );
                        }
                    });
                }
                Err(e) => {
                    log::warn!("accept 失败: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    });

    Ok(())
}

/// 处理一条手机发起的信令连接（PC 作为被动方）。
async fn handle_incoming(
    app: AppHandle,
    state: Arc<AppState>,
    stream: tokio::net::TcpStream,
) -> anyhow::Result<()> {
    let mut sig = Signaling::from_stream(stream)?;

    // 1. 等 Hello
    let hello = sig
        .recv(Duration::from_secs(5))
        .await?
        .ok_or_else(|| anyhow::anyhow!("等待 Hello 超时"))?;

    let (peer, code) = match hello {
        Signal::Hello { device, pairing_code } => (device, pairing_code),
        other => anyhow::bail!("期望 Hello，收到 {other:?}"),
    };

    if peer.role != Role::Phone {
        anyhow::bail!("只有手机端可以主动连接");
    }

    state.note_attach_result(&format!(
        "已收到 Hello（{} / {}），正在校验配对码",
        peer.name, peer.id
    ));
    log::info!(
        "收到 Hello：{} ({}) role={:?} app_version={}",
        peer.name,
        peer.id,
        peer.role,
        peer.app_version
    );

    // 2. 校验配对码
    let expected = state.pairing_code.read().await.clone();
    let result = verify_pairing(&code, &expected);

    if result != PairingResult::Paired {
        log::warn!(
            "来自 {} 的配对码校验失败：{result:?}（手机端可能使用了旧的配对码）",
            peer.name
        );
        sig.send(&Signal::Welcome {
            device: state.device.clone(),
            paired: false,
            reason: Some("配对码错误，请重新扫描二维码".into()),
        })
        .await?;
        anyhow::bail!("配对码验证失败: {result:?}");
    }

    // 3. 接受
    sig.send(&Signal::Welcome {
        device: state.device.clone(),
        paired: true,
        reason: None,
    })
    .await?;

    state.note_attach_result("Hello 与配对码校验通过，已回 Welcome，等待 Negotiate");
    state
        .set_session(SessionState::Connecting {
            phone_name: peer.name.clone(),
        })
        .await;

    let _ = app.emit(
        "linkcast://log",
        AppEvent::Log {
            level: "info".into(),
            message: format!("{} 已配对成功", peer.name),
        },
    );

    // 把已连接的手机登记进「附近设备」列表。
    //
    // # 为什么必须持续刷新
    //
    // `prune_stale_phones` 每 2 秒清理一次、8 秒未更新就删除。
    // 如果只在握手时写一次，8 秒后这台手机就会从列表里消失 ——
    // 用户看到的是「明明连着，PC 上却找不到」。
    //
    // 因此这里保存手机地址，在协商循环里每收到一条消息
    // （含 Ping/Pong 心跳）都刷新一次时间戳。
    let peer_ip = sig
        .peer_addr()
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|| "0.0.0.0".to_string());
    let peer_address = format!("{peer_ip}:{SIGNALING_PORT}");

    {
        // 若列表里已有同地址的「数据线合成设备」，说明这次是经 USB 网络共享接入
        let wired = state.is_wired_address(&peer_address).await
            || crate::net::is_usb_tether_ip(&peer_ip);
        let phone = DiscoveredPhone {
            address: peer_address.clone(),
            device: peer.clone(),
            requires_pairing: true,
            busy: true,
            last_seen_ms: now_ms(),
            wired,
        };
        state.upsert_phone(phone).await;
    }

    // 4. 进入协商 + 信令循环
    run_negotiation_loop(app, state, peer, sig, peer_address).await
}
/// 刷新某台手机在「附近设备」列表里的最后在线时间。
///
/// # 为什么要单独写一个函数
///
/// `prune_stale_phones` 会周期性删除超时设备。已连接的手机
/// 虽然不再发广播，但连接本身证明了它在线，需要在每次收到
/// 它的信令消息时刷新时间戳。
async fn refresh_phone(
    state: &Arc<AppState>,
    peer: &linkcast_core::protocol::DeviceInfo,
    address: &str,
) {
    let wired = state
        .phones
        .read()
        .await
        .get(&peer.id)
        .map(|p| p.wired)
        .unwrap_or(false);
    let phone = DiscoveredPhone {
        address: address.to_string(),
        device: peer.clone(),
        requires_pairing: true,
        busy: true,
        last_seen_ms: now_ms(),
        wired,
    };
    state.upsert_phone(phone).await;
}

/// 归一化旋转角度：只接受 0/90/180/270，其余视为 0。
pub(crate) fn normalize_rotation(rotation: u32) -> u32 {
    let r = rotation % 360;
    if r % 90 == 0 {
        r
    } else {
        0
    }
}

/// 旋转后的输出宽高（90/270 度时宽高互换）。
pub(crate) fn output_dimensions(width: u32, height: u32, rotation: u32) -> (u32, u32) {
    let rot = normalize_rotation(rotation);
    if rot == 90 || rot == 270 {
        (height, width)
    } else {
        (width, height)
    }
}

/// PC 端作为「被叫」时的协商循环。
pub async fn run_negotiation_loop(
    app: AppHandle,
    state: Arc<AppState>,
    peer: linkcast_core::protocol::DeviceInfo,
    mut sig: Signaling,
    peer_address: String,
) -> anyhow::Result<()> {
    state.set_session(SessionState::Negotiating).await;

    // 电脑端「断开」信号：用户点断开后立刻退出本循环，
    // 而不是等到下一次 30 秒信令超时（那样手机还会继续推流半分钟）。
    let mut stop_rx = state.subscribe_session_stop();
    let stop_baseline = *stop_rx.borrow_and_update();

    // 手机编码器的原始（传感器方向）参数与当前输出尺寸：
    // VideoOrientation 到达时据此计算新输出宽高并重建 OBS 输出。
    let mut encoded_video: Option<linkcast_core::protocol::VideoProfile> = None;
    let mut current_output_dims: Option<(u32, u32)> = None;

    // 媒体管线与输出句柄。协商完成后才真正启动。
    let mut pipeline: Option<crate::pipeline::MediaPipeline> = None;
    let mut video_output: Option<crate::output::VideoOutput> = None;
    let mut audio_output: Option<crate::output::AudioOutput> = None;
    let mut loopback: Option<crate::output::LoopbackSource> = None;
    #[cfg(windows)]
    let mut local_play: Option<crate::output::LocalPlayer> = None;

    #[cfg(windows)]
    let mut downlink: Option<crate::downlink::SpeakerDownlink> = None;

    // 每 500ms 向界面推送一次真实管线统计（收到多少包/帧、OBS 等输出是否启用）。
    //
    // # 踩过的坑
    //
    // 这段上报原来只写在旧的 `legacy_session` 里，新的「电脑发起 → 手机允许 →
    // 手机回连」走的是本函数，结果手机已经在推流、电脑也收到了画面，
    // 界面却一直显示「延迟 — / 帧率 — / 摄像头输出 未启用」。
    let mut stats_tick = tokio::time::interval(Duration::from_millis(500));
    stats_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // 统一收尾：停媒体管线、停系统声音下行，把界面状态置为「已断开」并退出。
    //
    // 以前只有「收到 Bye / recv 返回 None」的路径会做这件事；
    // 而 TCP 被重置（手机进程被杀、Wi-Fi 瞬断）时 recv/send 返回 Err，
    // 走的是 `?` 直接抛给 spawn 的外层 —— 管线虽然被 Drop 停掉，
    // 界面状态却一直停在「正在传输」。所以所有异常出口都必须走这里。
    macro_rules! finish {
        ($reason:expr) => {{
            if let Some(mut p) = pipeline.take() {
                p.stop();
            }
            #[cfg(windows)]
            if let Some(mut d) = downlink.take() {
                d.stop();
            }
            state
                .set_session(SessionState::Disconnected { reason: $reason })
                .await;
            return Ok(());
        }};
    }

    // 连续多少次（每次 10 秒）没收到手机的任何消息就判定断开。
    // 手机正常每秒上报 Stats、每 5~10 秒 Ping；允许 60 秒空窗，
    // 避免息屏/系统短暂冻结时被电脑端误判断开。
    let mut missed_heartbeats: u32 = 0;
    loop {
        let incoming = tokio::select! {
            r = sig.recv_outcome(Duration::from_secs(10)) => match r {
                Ok(RecvOutcome::Signal(signal)) => {
                    missed_heartbeats = 0;
                    Some(signal)
                }
                Ok(RecvOutcome::Timeout) => {
                    missed_heartbeats += 1;
                    if missed_heartbeats >= 6 {
                        log::warn!("{} 连续 {} 秒没有任何信令消息，判定断开", peer.name, missed_heartbeats * 10);
                        None
                    } else {
                        // 中途主动探活，让手机端有机会立刻回 Pong / 发现断线
                        if missed_heartbeats == 2 || missed_heartbeats == 4 {
                            let _ = tokio::time::timeout(
                                Duration::from_secs(2),
                                sig.send(&Signal::Ping { ts: now_ms() }),
                            )
                            .await;
                        }
                        continue;
                    }
                }
                Ok(RecvOutcome::Closed) => {
                    log::info!("{} 已关闭信令连接", peer.name);
                    None
                }
                Err(e) => {
                    // 手机进程被杀 / Wi-Fi 断开时，TCP 往往是 RST（10054）而不是优雅 EOF。
                    // 当作「断开」收尾，不要跳过状态复位。
                    log::warn!("{} 信令连接异常: {e}", peer.name);
                    None
                }
            },
            _ = stats_tick.tick() => {
                if let Some(p) = pipeline.as_ref() {
                    let s = p.stats();
                    let out = p.output_state();
                    #[cfg(windows)]
                    let speaker_downlink_active = downlink.is_some();
                    #[cfg(not(windows))]
                    let speaker_downlink_active = false;
                    let _ = app.emit(
                        "linkcast://pipeline-stats",
                        AppEvent::PipelineStats {
                            packets_received: s.packets_received,
                            video_frames_in: s.video_frames_in,
                            audio_frames_in: s.audio_frames_in,
                            jitter_depth_ms: s.jitter_depth_ms,
                            video_output_active: out.video_active,
                            audio_output_active: out.audio_active,
                            // 「电脑声音」对应的实际采集器是本轮的 SpeakerDownlink
                            // （旧 LoopbackSource 已由它取代），所以以它是否在跑为准。
                            loopback_active: out.loopback_active || speaker_downlink_active,
                        },
                    );
                }
                continue;
            }
            _ = crate::state::wait_session_stop(&mut stop_rx, stop_baseline) => {
                log::info!("电脑端主动断开 {}，通知对方并停止媒体管线", peer.name);
                // 先给手机发 Bye（1 秒超时，避免对端已失联时卡住收尾）
                let _ = tokio::time::timeout(
                    Duration::from_secs(1),
                    sig.send(&Signal::Bye {
                        reason: "电脑端已断开".into(),
                    }),
                )
                .await;
                // 停管线（含 OBS 摄像头输出、VB-Cable、本地播放）
                if let Some(mut p) = pipeline.take() {
                    p.stop();
                }
                // 停系统声音下行采集
                #[cfg(windows)]
                if let Some(mut d) = downlink.take() {
                    d.stop();
                }
                return Ok(());
            }
        };

        match incoming {
            Some(Signal::Negotiate { video, audio, features }) => {
                // 接受对方的提案（手机更了解自己的硬件能力）
                if let Err(e) = sig
                    .send(&Signal::Negotiated {
                        video: video.clone(),
                        audio,
                        features: features.clone(),
                    })
                    .await
                {
                    log::warn!("发送协商应答失败: {e}");
                    finish!("手机端已断开".to_string());
                }

                state
                    .note_attach_result("已收到 Negotiate 并回 Negotiated，推流通道建立");

                // 手机上报的 rotation/mirror 描述的是「传感器原始缓冲区 → 手机当前方向」。
                // 解码后的帧由 PC 按该方向旋转/镜像，输出尺寸随之互换。
                let rot = normalize_rotation(video.rotation);
                let out_dims = output_dimensions(video.width, video.height, rot);
                encoded_video = Some(video.clone());
                current_output_dims = Some(out_dims);
                let mut effective = video.clone();
                effective.width = out_dims.0;
                effective.height = out_dims.1;
                effective.rotation = rot;

                state
                    .set_session(SessionState::Streaming {
                        video: effective,
                        features: features.clone(),
                        latency_ms: 0.0,
                        fps: 0.0,
                    })
                    .await;

                // ---- 启动媒体管线（被动方也要接收）----
                //
                // 这段与 session.rs 里主动连接时的逻辑一致：
                // 先建输出队列，再启动管线，最后把输出交给管线管理。
                // 具体启动哪些输出由用户偏好决定（见 UserPrefs）。
                let prefs = state.prefs.read().await.clone();
                let mut video_tx = None;
                let mut audio_tx = None;
                let mut local_play_tx = None;

                #[cfg(windows)]
                {
                    // ---- 视频：OBS 虚拟摄像头 ----
                    if features.camera && prefs.output_to_obs {
                        if linkcast_video::obs_camera_installed() {
                            let (tx, rx) = crate::output::media_channel(2);
                            if let Some(out) = crate::output::start_video_output(
                                out_dims.0,
                                out_dims.1,
                                video.fps,
                                rx,
                            ) {
                                video_output = Some(out);
                                video_tx = Some(tx);
                                let _ = app.emit(
                                    "linkcast://log",
                                    AppEvent::Log {
                                        level: "info".into(),
                                        message: "画面已接入 OBS 虚拟摄像头".into(),
                                    },
                                );
                            }
                        } else {
                            let _ = app.emit(
                                "linkcast://log",
                                AppEvent::Log {
                                    level: "warn".into(),
                                    message: "未安装 OBS 虚拟摄像头，会议软件里看不到画面".into(),
                                },
                            );
                        }
                    }

                    // ---- 音频：VB-Cable 虚拟麦克风 ----
                    if features.microphone && prefs.output_to_virtual_mic {
                        if let Ok(Some(dev)) =
                            linkcast_audio::enumerate_devices().map(|inv| inv.virtual_output)
                        {
                            let (tx, rx) = crate::output::media_channel(6);
                            if let Some(out) =
                                crate::output::start_audio_output(dev.id.clone(), rx)
                            {
                                audio_output = Some(out);
                                audio_tx = Some(tx);
                                let _ = app.emit(
                                    "linkcast://log",
                                    AppEvent::Log {
                                        level: "info".into(),
                                        message: format!("麦克风已接入 {}", dev.name),
                                    },
                                );
                            }
                        } else {
                            let _ = app.emit(
                                "linkcast://log",
                                AppEvent::Log {
                                    level: "warn".into(),
                                    message: "未安装 VB-Cable，会议软件里选不到麦克风".into(),
                                },
                            );
                        }
                    }

                    // ---- 音频：本地播放（不依赖任何第三方软件）----
                    //
                    // 防回音：手机当扬声器（下行）开启时，如果本地播放也开着，
                    // 手机麦克风的声音会从 PC 扬声器出来，再被系统回环采回去
                    // 发到手机 —— 用户就会听到自己的回声。这里默认让本地播放
                    // 让路（echo_guard），保证「手机当扬声器」没有回音。
                    let suspend_local_for_echo =
                        prefs.echo_guard && prefs.send_system_audio && features.speaker;

                    if features.microphone && prefs.local_play && !suspend_local_for_echo {
                        let (tx, rx) = crate::output::media_channel(6);
                        if let Some(player) = crate::output::start_local_player(rx) {
                            let _ = app.emit(
                                "linkcast://log",
                                AppEvent::Log {
                                    level: "info".into(),
                                    message: "本地播放已开启，手机声音会直接从扬声器/耳机出来".into(),
                                },
                            );
                            local_play = Some(player);
                            local_play_tx = Some(tx);
                        } else {
                            let _ = app.emit(
                                "linkcast://log",
                                AppEvent::Log {
                                    level: "warn".into(),
                                    message: "本地播放启动失败（没找到可用的播放设备？）".into(),
                                },
                            );
                        }
                    } else if features.microphone && prefs.local_play && suspend_local_for_echo {
                        let _ = app.emit(
                            "linkcast://log",
                            AppEvent::Log {
                                level: "info".into(),
                                message: "防回音已开启：手机当扬声器期间暂停本地播放（设置里可关闭防回音）".into(),
                            },
                        );
                    }

                    // ---- 音频下行：电脑系统声音 → 手机 ----
                    //
                    // 这一段实现「手机当电脑扬声器」：
                    // 采集默认播放设备的回环信号，Opus 编码后发到手机的 47122。
                    //
                    // 之前这里是半成品：采集了却把接收端丢掉，数据从未发出。
                    // 现在交给 SpeakerDownlink 完整处理采集 → 编码 → 发送。
                    if features.speaker && prefs.send_system_audio {
                        match crate::downlink::SpeakerDownlink::start() {
                            Some(dl) => {
                                downlink = Some(dl);
                                let _ = app.emit(
                                    "linkcast://log",
                                    AppEvent::Log {
                                        level: "info".into(),
                                        message: "电脑声音已准备发往手机（手机外放/耳机将播放）".into(),
                                    },
                                );
                            }
                            None => {
                                let _ = app.emit(
                                    "linkcast://log",
                                    AppEvent::Log {
                                        level: "warn".into(),
                                        message: "电脑声音下行启动失败（端口 47122 被占用？）".into(),
                                    },
                                );
                            }
                        }
                    }
                }

                match crate::pipeline::MediaPipeline::start_with_all_outputs(
                    video.width,
                    video.height,
                    video.fps,
                    video_tx,
                    audio_tx,
                    local_play_tx,
                )
                .await
                {
                    Ok(mut p) => {
                        p.set_orientation(rot, video.mirror);
                        p.attach_outputs(video_output.take(), audio_output.take(), loopback.take());
                        #[cfg(windows)]
                        if let Some(player) = local_play.take() {
                            p.attach_local_player(player);
                        }
                        pipeline = Some(p);
                        let _ = app.emit(
                            "linkcast://log",
                            AppEvent::Log {
                                level: "info".into(),
                                message: "媒体接收已启动，等待手机画面".into(),
                            },
                        );
                    }
                    Err(e) => {
                        let _ = app.emit(
                            "linkcast://log",
                            AppEvent::Log {
                                level: "error".into(),
                                message: format!("媒体管线启动失败: {e}"),
                            },
                        );
                    }
                }
            }
            Some(Signal::Start) => {
                log::info!("{} 开始推流", peer.name);
                // TODO(M2): 挂载 WebRTC answerer
            }
            Some(Signal::Sdp { .. }) | Some(Signal::Ice { .. }) => {
                // TODO(M2): 交给 WebRTC peer connection
                log::debug!("收到 SDP/ICE，M2 阶段处理");
            }
            Some(Signal::Stats {
                latency_ms,
                bitrate,
                fps,
                dropped_frames,
                thermal_level,
            }) => {
                let _ = state.record_latency(latency_ms as f32, thermal_level).await;
                let (mean, p95) = state.latency_summary().await;
                let _ = app.emit(
                    "linkcast://stats",
                    AppEvent::Stats {
                        latency_ms: mean,
                        p95_ms: p95,
                        fps: fps as f32,
                        bitrate,
                        dropped_frames,
                    },
                );
            }
            Some(Signal::VideoOrientation { rotation, mirror }) => {
                let rot = normalize_rotation(rotation);
                log::info!(
                    "{} 画面方向变化: 顺时针 {rot}°，镜像={mirror}",
                    peer.name
                );
                let mut new_dims = current_output_dims;
                if let Some(base) = encoded_video.as_ref() {
                    let dims = output_dimensions(base.width, base.height, rot);
                    new_dims = Some(dims);
                    if let Some(p) = pipeline.as_mut() {
                        p.set_orientation(rot, mirror);
                        if current_output_dims != Some(dims) && p.has_video_output() {
                            if p.replace_video_output(dims.0, dims.1, base.fps) {
                                log::info!("OBS 输出已切换为 {}x{}", dims.0, dims.1);
                            } else {
                                log::warn!(
                                    "OBS 输出重建失败，画面可能暂时不可用（{}x{}）",
                                    dims.0,
                                    dims.1
                                );
                            }
                            current_output_dims = Some(dims);
                        } else {
                            current_output_dims = Some(dims);
                        }
                    }
                }
                // 同步会话状态里的输出尺寸与方向，界面实时显示
                let next = {
                    let cur = state.session.read().await.clone();
                    match cur {
                        SessionState::Streaming {
                            mut video,
                            features,
                            latency_ms,
                            fps,
                        } => {
                            if let Some(base) = encoded_video.as_ref() {
                                video.fps = base.fps;
                                video.bitrate = base.bitrate;
                            }
                            if let Some((w, h)) = new_dims {
                                video.width = w;
                                video.height = h;
                            }
                            video.rotation = rot;
                            video.mirror = mirror;
                            Some(SessionState::Streaming {
                                video,
                                features,
                                latency_ms,
                                fps,
                            })
                        }
                        _ => None,
                    }
                };
                if let Some(s) = next {
                    state.set_session(s).await;
                }
            }
            Some(Signal::Ping { ts }) => {
                // 每次心跳都刷新「最后在线时间」，避免被 prune 掉。
                //
                // 手机端每 10 秒发一次 Ping，而清理阈值是 8 秒 ——
                // 光靠 Ping 会刚好卡在边界上，所以协商循环的**其他消息**
                // 也会刷新（见下面 match 开头）。
                refresh_phone(&state, &peer, &peer_address).await;
                if let Err(e) = sig.send(&Signal::Pong { ts }).await {
                    log::warn!("发送心跳应答失败: {e}");
                    finish!("手机端已断开".to_string());
                }
            }
            Some(Signal::Bye { reason }) => {
                log::info!("{} 断开: {reason}", peer.name);
                finish!(reason);
            }
            Some(Signal::Error { message, .. }) => {
                finish!(format!("手机端错误: {message}"));
            }
            Some(_) => {}
            None => {
                // recv 返回 None 可能是超时，也可能是对端关闭/重置连接。
                // 两种情况都收尾并回到空闲，不能只 bail 让界面卡在「正在传输」。
                log::info!("{} 已断开（信令关闭或超时）", peer.name);
                finish!("手机端已断开".to_string());
            }
        }
    }
}

/// 构造手机端设备信息（仅用于测试和文档示例）。
pub fn example_phone_device() -> linkcast_core::protocol::DeviceInfo {
    linkcast_core::protocol::DeviceInfo::new("手机", Role::Phone, Capabilities::phone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_is_normalized_to_quarter_turns() {
        assert_eq!(normalize_rotation(0), 0);
        assert_eq!(normalize_rotation(90), 90);
        assert_eq!(normalize_rotation(360), 0);
        assert_eq!(normalize_rotation(450), 90);
        assert_eq!(normalize_rotation(45), 0);
    }

    #[test]
    fn output_dimensions_swap_on_quarter_turns() {
        assert_eq!(output_dimensions(1920, 1080, 0), (1920, 1080));
        assert_eq!(output_dimensions(1920, 1080, 90), (1080, 1920));
        assert_eq!(output_dimensions(1920, 1080, 180), (1920, 1080));
        assert_eq!(output_dimensions(1920, 1080, 270), (1080, 1920));
    }
}
