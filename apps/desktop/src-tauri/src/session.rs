//! 会话：一次完整的「连接 → 握手 → 协商 → 传输 → 断开」
//!
//! 这个模块把信令、状态机、事件串起来。
//! 媒体管线（WebRTC/编解码）在 M2 接入，这里先留出清晰的挂载点。

use std::sync::Arc;
use std::time::Duration;

use tauri::{AppHandle, Emitter};
use tokio::sync::watch;

use linkcast_core::protocol::{DeviceInfo, FeatureSet, Role, Signal, VideoProfile};
use linkcast_core::signaling::{check_version, verify_pairing, PairingResult};

use crate::state::{AppEvent, AppState, DiscoveredPhone, SessionState};

/// 握手超时。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// 常规信令超时（心跳）。
const SIGNAL_TIMEOUT: Duration = Duration::from_secs(30);
/// 「PC 请求连接」等待用户确认的超时。
///
/// # 为什么必须与握手超时分开
///
/// 这个值是**给人看的**：用户听到提示、看清弹窗上的电脑名、
/// 判断是不是自己发起的，再点「允许」—— 5 秒根本不够。
///
/// 之前误用 `HANDSHAKE_TIMEOUT`（5 秒），导致 PC 端几乎必然
/// 在用户点确认之前就放弃，功能看起来「永远连不上」。
///
/// 手机端会等 55 秒（比这里少 5 秒），保证手机先判定超时并回拒绝，
/// 而不是让 PC 端先断开、手机上留一个点了没反应的弹窗。
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);

/// 用户确认后，等待手机真正连回来推流的最长时间。
///
/// 手机端在回完 `ConnectAccepted` 后立刻调用 `connect_blocking`，
/// 正常耗时在 1 秒以内；这里给 15 秒余量，覆盖弱网和设备繁忙的情况。
const PHONE_ATTACH_TIMEOUT: Duration = Duration::from_secs(15);

/// 轮询等待手机连回来并开始推流。
///
/// # 判断依据
///
/// 手机连回来后会走 `run_negotiation_loop`，把会话切成 `Streaming`，
/// 同时把该设备标为 busy。两者任一出现即认为已接上。
///
/// 这里不做「监听事件」，而是简单的 100ms 轮询 ——
/// 这段代码每次连接只跑一次、最多 150 次，开销可以忽略，
/// 却避免了为一次握手引入额外的通知通道。
async fn wait_for_phone_attach(
    state: &Arc<AppState>,
    device_id: &str,
    timeout: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        {
            let session = state.session.read().await;
            // 手机回连后依次经过：配对成功 → Negotiating（run_negotiation_loop 入口）
            // → 收到 Negotiate → Streaming。看到前两者任一即说明回连已经到达。
            if matches!(
                *session,
                SessionState::Negotiating | SessionState::Streaming { .. }
            ) {
                return true;
            }
        }
        {
            let phones = state.phones.read().await;
            if phones.get(device_id).map(|p| p.busy).unwrap_or(false) {
                return true;
            }
        }

        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `session_inner` 的结局。
enum SessionInnerOutcome {
    /// 手机已同意并连回来：后续由 `run_negotiation_loop` 接管会话，
    /// 这里绝不能再改会话状态，否则会把正在传输的状态覆盖成「空闲」。
    Attached,
    /// 等待过程中用户点了「断开」。
    Cancelled,
}

/// 运行一次会话（在后台任务中）。
///
/// # 职责边界
///
/// PC 主动发起时只负责「请求 → 等用户允许 → 等手机回连」。
/// 一旦手机连回来，`run_negotiation_loop` 就接管了会话状态与媒体管线，
/// 这个任务必须**安静退出**，不能像以前那样在结尾把状态置成
/// `Disconnected → Idle`（那会把刚建立的传输状态覆盖掉，界面闪回空闲）。
pub async fn run_session(app: AppHandle, state: Arc<AppState>, phone: DiscoveredPhone) {
    let phone_name = phone.device.name.clone();

    // 先订阅停止信号再写入 Connecting，避免漏掉这中间发生的「断开」。
    let mut stop_rx = state.subscribe_session_stop();
    let baseline = *stop_rx.borrow_and_update();

    state
        .set_session(SessionState::Connecting {
            phone_name: phone_name.clone(),
        })
        .await;

    match session_inner(&app, &state, phone, &mut stop_rx, baseline).await {
        Ok(SessionInnerOutcome::Attached) => {
            log::info!("{phone_name} 已接入，后续由信令循环管理");
        }
        Ok(SessionInnerOutcome::Cancelled) => {
            log::info!("连接 {phone_name} 已被用户取消");
            // disconnect 命令已经把状态置为 Idle；只有状态还停在本次 Connecting 时才复位
            if matches!(*state.session.read().await, SessionState::Connecting { .. }) {
                state.set_session(SessionState::Idle).await;
            }
        }
        Err(e) => {
            log::error!("会话失败: {e}");
            let _ = app.emit(
                "linkcast://log",
                AppEvent::Log {
                    level: "error".into(),
                    message: format!("连接 {phone_name} 失败: {e}"),
                },
            );
            state
                .set_session(SessionState::Disconnected {
                    reason: e.to_string(),
                })
                .await;

            // 稍后回到 Idle，让 UI 可以重新连接
            tokio::time::sleep(Duration::from_millis(800)).await;
            if matches!(*state.session.read().await, SessionState::Disconnected { .. }) {
                state.set_session(SessionState::Idle).await;
            }
        }
    }
}

async fn session_inner(
    app: &AppHandle,
    state: &Arc<AppState>,
    phone: DiscoveredPhone,
    stop_rx: &mut watch::Receiver<u64>,
    stop_baseline: u64,
) -> anyhow::Result<SessionInnerOutcome> {
    // ---- 1. 发送连接请求 ----
    //
    // # 现在的连接方向
    //
    // 用户在 PC 上点击手机卡片后：
    // 1. PC 连手机的 47130，发 ConnectRequest
    // 2. 手机弹窗，用户点「允许」
    // 3. 手机回 ConnectAccepted（带自己的 DeviceInfo）
    // 4. 手机主动连回 PC:47120 推流
    //
    // 所以 PC 这边只负责「请求 + 等待确认」，
    // 拿到 ConnectAccepted 后就可以结束这条连接，
    // 后续协商由手机发起的连接走 `run_negotiation_loop`。
    //
    // 连手机的**反向监听端口**（47130），不是 47120 ——
    // 47120 是 PC 自己监听的，手机不监听。
    let reverse_addr = {
        let ip = phone
            .address
            .rsplit_once(':')
            .map(|(ip, _port)| ip)
            .unwrap_or(phone.address.as_str());
        format!("{ip}:47130")
    };
    let mut sig = linkcast_core::signaling::connect(&reverse_addr).await?;

    let code = state.pairing_code.read().await.clone();
    sig.send(&Signal::ConnectRequest {
        device: state.device.clone(),
        pairing_code: code,
    })
    .await?;

    let accepted = tokio::select! {
        r = sig.recv(CONFIRM_TIMEOUT) => {
            r?.ok_or_else(|| anyhow::anyhow!("手机未响应连接请求"))?
        }
        _ = crate::state::wait_session_stop(stop_rx, stop_baseline) => {
            log::info!("等待 {} 确认时用户取消", phone.device.name);
            return Ok(SessionInnerOutcome::Cancelled);
        }
    };

    match accepted {
        Signal::ConnectAccepted { device } => {
            check_version(&device)?;
            log::info!("{} 已允许连接，等待其主动接入", device.name);

            let _ = app.emit(
                "linkcast://log",
                AppEvent::Log {
                    level: "info".into(),
                    message: format!("{} 已允许连接，正在建立媒体通道…", device.name),
                },
            );

            // ============================================================
            // 等手机连回来，中途不能把状态打回 Idle
            // ============================================================
            //
            // # 为什么要在这里阻塞
            //
            // `run_session` 在外层会做两件事：
            //   1. 收到 Ok(()) → 置 Disconnected
            //   2. 800ms 后若仍是 Disconnected → 置 Idle
            //
            // 而手机确实要「先回 ConnectAccepted，再发起新连接推流」，
            // 两步之间有几十到几百毫秒的间隔。如果这里立刻返回，
            // 界面会先闪一下「连接已关闭」，再变回空闲 ——
            // 用户看到的就是「点了连接，好像失败了一下」。
            //
            // 这里保持阻塞，直到手机的回连被 `run_negotiation_loop`
            // 接管（届时 session 状态会变成 Streaming，
            // `wait_for_phone_attach` 返回 true）。
            //
            // 若手机因故没连回来（用户把 App 切走、WiFi 切换等），
            // 超时后返回 Ok，外层照常回到 Idle，不会卡死。
            let attached = tokio::select! {
                a = wait_for_phone_attach(state, &device.id, PHONE_ATTACH_TIMEOUT) => a,
                _ = crate::state::wait_session_stop(stop_rx, stop_baseline) => {
                    log::info!("等待 {} 接入时用户取消", device.name);
                    return Ok(SessionInnerOutcome::Cancelled);
                }
            };
            if !attached {
                // 把最近一次回连接入尝试的结果附在错误里，方便直接定位是
                // 「手机没连回来」还是「连到了但握手失败」。
                let diag = state.attach_summary();
                anyhow::bail!("手机已允许连接，但未在时限内建立推流通道（{diag}）");
            }
            return Ok(SessionInnerOutcome::Attached);
        }
        Signal::ConnectRejected { reason } => {
            anyhow::bail!("对方拒绝连接: {reason}");
        }
        Signal::Hello { .. } | Signal::Welcome { .. } => {
            // 兼容旧版手机（它只会走「手机主动连 PC」）
            anyhow::bail!("手机端版本过旧，请更新手机 App 后重试");
        }
        other => anyhow::bail!("未预期的连接响应: {other:?}"),
    }
}

/// 旧的「PC 作为客户端发起完整会话」流程（暂未启用）。
///
/// 保留代码是因为手机端可能后续需要「PC 下发媒体」方向，
/// 目前统一走「手机主动推流」。
#[allow(dead_code)]
async fn legacy_session(
    app: &AppHandle,
    state: &Arc<AppState>,
    phone: DiscoveredPhone,
) -> anyhow::Result<()> {
    log::info!("连接 {}", phone.device.name);

    let mut sig = linkcast_core::signaling::connect(phone.address.as_str()).await?;

    // ---- 1. 发送 Hello ----
    let code = state.pairing_code.read().await.clone();
    sig.send(&Signal::Hello {
        device: state.device.clone(),
        pairing_code: code,
    })
    .await?;

    // ---- 2. 等待 Welcome ----
    let welcome = sig
        .recv(HANDSHAKE_TIMEOUT)
        .await?
        .ok_or_else(|| anyhow::anyhow!("握手超时，手机端未响应"))?;

    let (peer, paired) = match welcome {
        Signal::Welcome { device, paired, reason } => {
            check_version(&device)?;
            if !paired {
                anyhow::bail!("对方拒绝配对: {}", reason.unwrap_or_else(|| "配对码错误".into()));
            }
            (device, paired)
        }
        Signal::Error { message, .. } => anyhow::bail!("对方返回错误: {message}"),
        other => anyhow::bail!("未预期的握手响应: {other:?}"),
    };
    let _ = paired;

    // ---- 3. 协商媒体参数 ----
    state.set_session(SessionState::Negotiating).await;

    let features = FeatureSet {
        camera: peer.capabilities.camera,
        microphone: peer.capabilities.microphone,
        speaker: peer.capabilities.speaker,
    };
    let video = VideoProfile::default();
    let audio = Default::default();

    sig.send(&Signal::Negotiate {
        video: video.clone(),
        audio,
        features: features.clone(),
    })
    .await?;

    let negotiated = sig
        .recv(HANDSHAKE_TIMEOUT)
        .await?
        .ok_or_else(|| anyhow::anyhow!("协商超时"))?;

    let (final_video, final_features) = match negotiated {
        Signal::Negotiated { video, features, .. } => (video, features),
        Signal::Error { message, .. } => anyhow::bail!("协商失败: {message}"),
        other => anyhow::bail!("未预期的协商响应: {other:?}"),
    };

    // ---- 4. 进入传输态 ----
    state
        .set_session(SessionState::Streaming {
            video: final_video.clone(),
            features: final_features.clone(),
            latency_ms: 0.0,
            fps: 0.0,
        })
        .await;

    // ---- 5. 启动媒体管线 ----
    //
    // 这是「手机画面进入电脑」的真正起点：
    // 绑定 UDP 47121、起接收循环、解码 H.264、按能力启用各输出通道。
    //
    // 由于输出队列需要在启动时一并传入（避免竞态），
    // 先创建输出，再启动管线。
    let mut video_tx = None;
    let mut audio_tx = None;
    let mut video_output = None;
    let mut audio_output = None;
    let mut loopback = None;

    #[cfg(windows)]
    {
        // 视频输出：解码后的 NV12 → OBS 虚拟摄像头
        if final_features.camera && linkcast_video::obs_camera_installed() {
            let (tx, rx) = crate::output::media_channel(2);
            match crate::output::start_video_output(
                final_video.width,
                final_video.height,
                final_video.fps,
                rx,
            ) {
                Some(out) => {
                    video_output = Some(out);
                    video_tx = Some(tx);
                    let _ = app.emit(
                        "linkcast://log",
                        AppEvent::Log {
                            level: "info".into(),
                            message: "摄像头输出已就绪（OBS Virtual Camera）".into(),
                        },
                    );
                }
                None => {
                    let _ = app.emit(
                        "linkcast://log",
                        AppEvent::Log {
                            level: "warn".into(),
                            message: "OBS 虚拟摄像头启动失败".into(),
                        },
                    );
                }
            }
        } else if final_features.camera {
            let _ = app.emit(
                "linkcast://log",
                AppEvent::Log {
                    level: "warn".into(),
                    message: "未安装 OBS 虚拟摄像头，画面无法输出到会议软件".into(),
                },
            );
        }

        // 音频输出：Opus 解码后的 PCM → VB-Cable
        if final_features.microphone {
            match linkcast_audio::enumerate_devices().map(|inv| inv.virtual_output) {
                Ok(Some(dev)) => {
                    let (tx, rx) = crate::output::media_channel(6);
                    match crate::output::start_audio_output(dev.id.clone(), rx) {
                        Some(out) => {
                            audio_output = Some(out);
                            audio_tx = Some(tx);
                            let _ = app.emit(
                                "linkcast://log",
                                AppEvent::Log {
                                    level: "info".into(),
                                    message: format!("麦克风输出已就绪（{}）", dev.name),
                                },
                            );
                        }
                        None => {
                            let _ = app.emit(
                                "linkcast://log",
                                AppEvent::Log {
                                    level: "warn".into(),
                                    message: "虚拟声卡打开失败".into(),
                                },
                            );
                        }
                    }
                }
                _ => {
                    let _ = app.emit(
                        "linkcast://log",
                        AppEvent::Log {
                            level: "warn".into(),
                            message: "未检测到 VB-Cable，手机麦克风无法传给会议软件".into(),
                        },
                    );
                }
            }
        }

        // 扬声器：电脑系统声音 → 手机（需求 A）
        if final_features.speaker {
            let (tx, _rx) = crate::output::media_channel::<Vec<u8>>(20);
            match crate::output::start_loopback_source(tx) {
                Some(src) => {
                    loopback = Some(src);
                    let _ = app.emit(
                        "linkcast://log",
                        AppEvent::Log {
                            level: "info".into(),
                            message: "系统声音采集已就绪（电脑声音会传到手机）".into(),
                        },
                    );
                }
                None => {
                    let _ = app.emit(
                        "linkcast://log",
                        AppEvent::Log {
                            level: "warn".into(),
                            message: "系统声音采集启动失败".into(),
                        },
                    );
                }
            }
        }
    }

    // 启动管线，把输出队列接进去
    let pipeline_result = crate::pipeline::MediaPipeline::start_with_outputs(
        final_video.width,
        final_video.height,
        final_video.fps,
        video_tx,
        audio_tx,
    )
    .await;

    let mut pipeline = match pipeline_result {
        Ok(p) => Some(p),
        Err(e) => {
            log::error!("媒体管线启动失败: {e}");
            let _ = app.emit(
                "linkcast://log",
                AppEvent::Log {
                    level: "error".into(),
                    message: format!("媒体管线启动失败: {e}"),
                },
            );
            None
        }
    };

    // 把输出句柄交给管线管理，保证 Drop 时正确释放
    if let Some(p) = pipeline.as_mut() {
        p.attach_outputs(video_output, audio_output, loopback);
    }

    sig.send(&Signal::Start).await?;

    let mut last_stats = std::time::Instant::now();
    let mut last_pipeline_poll = std::time::Instant::now();

    loop {
        // 每 500ms 上报一次管线统计（真实收到的包/帧数）
        if last_pipeline_poll.elapsed() > Duration::from_millis(500) {
            if let Some(p) = pipeline.as_ref() {
                let s = p.stats();
                let out = p.output_state();
                let _ = app.emit(
                    "linkcast://pipeline-stats",
                    AppEvent::PipelineStats {
                        packets_received: s.packets_received,
                        video_frames_in: s.video_frames_in,
                        audio_frames_in: s.audio_frames_in,
                        jitter_depth_ms: s.jitter_depth_ms,
                        video_output_active: out.video_active,
                        audio_output_active: out.audio_active,
                        loopback_active: out.loopback_active,
                    },
                );
            }
            last_pipeline_poll = std::time::Instant::now();
        }

        match sig.recv(SIGNAL_TIMEOUT).await? {
            None => {
                // 超时：发一次 ping 探活
                let ts = crate::state::now_ms();
                sig.send(&Signal::Ping { ts }).await?;
                continue;
            }
            Some(Signal::Ping { ts }) => {
                sig.send(&Signal::Pong { ts }).await?;
            }
            Some(Signal::Pong { .. }) => {}
            Some(Signal::Stats {
                latency_ms,
                bitrate,
                fps,
                dropped_frames,
                thermal_level,
            }) => {
                let (_tier, _profile) =
                    state.record_latency(latency_ms as f32, thermal_level).await;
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

                // 把会话状态里的延迟/帧率同步给 UI
                if let SessionState::Streaming { video, features, .. } =
                    state.session.read().await.clone()
                {
                    state
                        .set_session(SessionState::Streaming {
                            video,
                            features,
                            latency_ms: mean,
                            fps: fps as f32,
                        })
                        .await;
                }

                last_stats = std::time::Instant::now();
            }
            Some(Signal::Pause) => {
                log::info!("对端暂停");
            }
            Some(Signal::Resume) => {
                log::info!("对端恢复");
            }
            Some(Signal::Bye { reason }) => {
                log::info!("对端断开: {reason}");
                return Ok(());
            }
            Some(Signal::Error { code, message }) => {
                anyhow::bail!("对端错误 {code}: {message}");
            }
            Some(other) => {
                log::debug!("忽略信令: {other:?}");
            }
        }

        // 超过 90 秒没有任何统计，视为连接已死
        if last_stats.elapsed() > Duration::from_secs(90) {
            anyhow::bail!("长时间未收到统计数据，连接可能已中断");
        }
    }
}

/// 手机端连接时用的「是否接受配对」判断（PC 端作为被动方时使用）。
pub fn accept_pairing(code: &str, expected: &str) -> PairingResult {
    verify_pairing(code, expected)
}

/// 构造 PC 设备信息。
///
/// 注意：`DeviceInfo::new` 里的 `app_version` 取的是 linkcast-core 的包版本
/// （0.1.3），不是桌面端自身版本。手机端会按 Welcome 里的电脑版本判断
/// 是否支持 `VideoOrientation` 信令，所以这里必须改成桌面包版本。
pub fn desktop_device() -> DeviceInfo {
    let mut d = DeviceInfo::new(
        crate::net::device_display_name(),
        Role::Desktop,
        linkcast_core::protocol::Capabilities::desktop(),
    );
    d.app_version = env!("CARGO_PKG_VERSION").to_string();
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_device_has_system_audio() {
        let d = desktop_device();
        assert!(d.capabilities.system_audio);
        assert!(!d.capabilities.camera);
    }

    #[test]
    fn desktop_device_reports_desktop_package_version() {
        let d = desktop_device();
        assert_eq!(d.app_version, env!("CARGO_PKG_VERSION"));
        assert_ne!(d.app_version, "0.1.3", "不能沿用 linkcast-core 的版本号");
    }

    #[test]
    fn accepts_correct_code() {
        assert_eq!(accept_pairing("123456", "123456"), PairingResult::Paired);
    }
}
