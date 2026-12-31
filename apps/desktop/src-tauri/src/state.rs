//! 桌面端共享状态
//!
//! 管理：发现的设备列表、当前配对码、当前会话状态。
//! 所有状态变化都会通过 Tauri 事件推给前端。

use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::Emitter;
use tokio::sync::{broadcast, watch, Mutex, RwLock};

use linkcast_core::protocol::{DeviceInfo, FeatureSet, VideoProfile};
use linkcast_core::latency::{AdaptiveController, ThermalLevel};

/// 被发现的手机。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredPhone {
    pub device: DeviceInfo,
    /// 连接用地址（IP:信令端口）
    pub address: String,
    pub requires_pairing: bool,
    pub busy: bool,
    /// 最近一次收到广播的时间戳（Unix 毫秒）
    pub last_seen_ms: u64,
    /// 是否经 USB 数据线网络共享（RNDIS/NCM）发现/连接
    #[serde(default)]
    pub wired: bool,
}

/// 会话生命周期状态。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
#[derive(Default)]
pub enum SessionState {
    /// 空闲，等待手机连接
    #[default]
    Idle,
    /// 正在握手
    Connecting { phone_name: String },
    /// 正在协商媒体参数
    Negotiating,
    /// 正在传输
    Streaming {
        video: VideoProfile,
        features: FeatureSet,
        latency_ms: f32,
        fps: f32,
    },
    /// 已断开
    Disconnected { reason: String },
}


/// 最近一次「手机主动连入 PC:47120」的诊断记录。
///
/// # 为什么需要它
///
/// 电脑端超时报「手机已允许连接，但未在时限内建立推流通道」时，
/// 用户只能看到这一句话，无法区分：
///   - 手机根本没连回来（TCP 都没到）；
///   - 连到了但 Hello 超时 / 配对码不一致 / 版本不兼容。
/// 把最近一次接入尝试的结果记下来，超时报错时一并展示，
/// 排查时不用翻日志就能知道断在哪一环。
#[derive(Debug, Clone, Default)]
pub struct AttachDiag {
    /// 最近一次 TCP 接入的时间（Unix 毫秒，0 表示还没收到过）
    pub last_accept_ms: u64,
    /// 最近一次接入的地址
    pub last_accept_addr: String,
    /// 最近一次接入进行到哪一步 / 失败原因
    pub last_result: String,
}

/// 应用运行时状态。
pub struct AppState {
    /// 本机设备信息
    pub device: DeviceInfo,
    /// 本次会话配对码
    pub pairing_code: Arc<RwLock<String>>,
    /// 已发现的手机，key 是设备 ID
    pub phones: Arc<RwLock<HashMap<String, DiscoveredPhone>>>,
    /// 当前会话状态
    pub session: Arc<RwLock<SessionState>>,
    /// 事件总线，推给前端
    ///
    /// # 这个字段的作用范围
    ///
    /// 它是 **tokio broadcast channel**，只用于进程内部订阅
    /// （比如测试或未来的内部消费者）。
    ///
    /// **它不会自动到达前端！** 前端监听的是 Tauri IPC 事件
    /// （`linkcast://phones-updated` 等），必须通过 `app.emit()` 发送。
    ///
    /// 之前这里只有 tokio broadcast，没有 Tauri emit，
    /// 导致「后端已登记手机、界面却始终显示没有发现」——
    /// 排查时后端日志一切正常，但前端永远收不到。
    pub events: broadcast::Sender<AppEvent>,
    /// Tauri 应用句柄，用于把事件推给前端
    ///
    /// # 为什么必须放在这里
    ///
    /// `state.emit()` 被调用点遍布 `server.rs` / `session.rs` 等，
    /// 如果每个调用点都自己 `app.emit()`，容易漏且重复。
    /// 统一放在 `emit()` 里最可靠。
    ///
    /// 初始化时（`AppState::new`）还没有 `AppHandle`，
    /// 所以用 `RwLock` 允许 setup 阶段再注入。
    pub app_handle: Arc<RwLock<Option<tauri::AppHandle>>>,
    /// 自适应控制器
    pub adaptive: Arc<Mutex<AdaptiveController>>,
    /// 用户偏好
    pub prefs: Arc<RwLock<UserPrefs>>,
    /// 应用级设置（关闭窗口行为 / 开机自启动）
    ///
    /// 用 std Mutex 而不是 tokio：窗口关闭回调是同步上下文，
    /// 而且这些读写都是毫秒级，不需要 async。
    pub settings: Arc<std::sync::Mutex<crate::settings::AppSettings>>,
    /// 会话停止信号：每次「PC 主动断开」自增一代。
    ///
    /// 会话线程（等待手机确认 / 等待回连 / 信令循环）在 `select!` 里监听它，
    /// 收到变化后立刻收尾。之前「断开」只改界面状态，
    /// TCP、媒体管线与下行采集都还在跑，再点连接就会碰到旧任务。
    pub session_cancel: Arc<watch::Sender<u64>>,
    /// 最近一次手机回连接入的诊断信息（同步锁：只在接入/超时路径短临界区访问）
    pub attach_diag: Arc<std::sync::Mutex<AttachDiag>>,
}

/// 用户可调的输出偏好。
///
/// 这些开关决定「解码后的音视频最后送到哪里」：
/// 会议软件用（OBS/VB-Cable）还是自己听（本地播放）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPrefs {
    /// 输出到 OBS 虚拟摄像头（会议软件能看到）
    pub output_to_obs: bool,
    /// 输出到 VB-Cable 虚拟麦克风（会议软件能听到）
    pub output_to_virtual_mic: bool,
    /// 本地播放：直接从自己的扬声器/耳机出声，**不需要装任何东西**
    pub local_play: bool,
    /// 采集电脑系统声音发给手机（手机当扬声器用）
    pub send_system_audio: bool,
    /// 防回音：同时开启「本地播放」和「电脑声音发到手机」时，
    /// 暂停本地播放，避免手机麦克风的声音被系统回环采回去形成回音。
    pub echo_guard: bool,
}

impl Default for UserPrefs {
    fn default() -> Self {
        Self {
            output_to_obs: true,
            output_to_virtual_mic: true,
            // 默认开本地播放：即使没装 OBS/VB-Cable，用户也能立刻看到效果
            local_play: true,
            // 默认开「电脑声音 → 手机」：这是「手机当扬声器」的核心功能
            send_system_audio: true,
            // 默认开防回音：两者同时开时自动让本地播放让路
            echo_guard: true,
        }
    }
}

/// 推给前端的事件。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AppEvent {
    /// 手机列表变化
    PhonesUpdated { phones: Vec<DiscoveredPhone> },
    /// 会话状态变化
    SessionChanged { state: SessionState },
    /// 配对码刷新
    PairingCodeChanged { code: String },
    /// 运行时统计
    Stats {
        latency_ms: f32,
        p95_ms: f32,
        fps: f32,
        bitrate: u32,
        dropped_frames: u64,
    },
    /// 日志消息
    Log { level: String, message: String },
    /// 环境检查结果（OBS / VB-Cable 是否已安装）
    EnvironmentChecked { obs_camera: bool, virtual_audio_in: bool, virtual_audio_out: bool },
    /// 媒体管线实时统计
    PipelineStats {
        packets_received: u64,
        video_frames_in: u64,
        audio_frames_in: u64,
        jitter_depth_ms: u32,
        video_output_active: bool,
        audio_output_active: bool,
        loopback_active: bool,
    },
}

impl AppState {
    pub fn new(device: DeviceInfo, pairing_code: String) -> Arc<Self> {
        let (tx, _rx) = broadcast::channel(256);
        let (cancel_tx, _cancel_rx) = watch::channel(0u64);
        Arc::new(Self {
            device,
            pairing_code: Arc::new(RwLock::new(pairing_code)),
            phones: Arc::new(RwLock::new(HashMap::new())),
            session: Arc::new(RwLock::new(SessionState::Idle)),
            events: tx,
            adaptive: Arc::new(Mutex::new(AdaptiveController::new())),
            prefs: Arc::new(RwLock::new(UserPrefs::default())),
            settings: Arc::new(std::sync::Mutex::new(
                crate::settings::AppSettings::load(),
            )),
            app_handle: Arc::new(RwLock::new(None)),
            session_cancel: Arc::new(cancel_tx),
            attach_diag: Arc::new(std::sync::Mutex::new(AttachDiag::default())),
        })
    }

    /// 记录一次手机 TCP 接入（只说明连到了 PC:47120，还不算握手完成）。
    pub fn note_attach_accept(&self, addr: &str) {
        if let Ok(mut g) = self.attach_diag.lock() {
            g.last_accept_ms = now_ms();
            g.last_accept_addr = addr.to_string();
            g.last_result = "已收到手机 TCP 连接，等待 Hello".into();
        }
    }

    /// 记录最近一次接入尝试的结果（成功进展或失败原因）。
    pub fn note_attach_result(&self, result: &str) {
        if let Ok(mut g) = self.attach_diag.lock() {
            g.last_result = result.to_string();
        }
    }

    /// 生成一句可读的接入诊断摘要，用于超时错误提示。
    pub fn attach_summary(&self) -> String {
        let Ok(g) = self.attach_diag.lock() else {
            return "接入诊断不可用".into();
        };
        if g.last_accept_ms == 0 {
            return "15 秒内未收到手机连回 PC:47120 的任何 TCP 连接（请检查手机到电脑的局域网/防火墙是否放行 TCP 47120）".into();
        }
        let secs = now_ms().saturating_sub(g.last_accept_ms) as f64 / 1000.0;
        format!(
            "最近一次收到手机接入：{}（{} 秒前），进展/结果：{}",
            g.last_accept_addr, secs, g.last_result
        )
    }

    /// 清空手机列表里的 `busy` 标记（会话结束时调用）。
    async fn clear_busy_phones(&self) {
        let mut phones = self.phones.write().await;
        let mut changed = false;
        for p in phones.values_mut() {
            if p.busy {
                p.busy = false;
                changed = true;
            }
        }
        if changed {
            let list = Self::sorted_phones(&phones);
            drop(phones);
            self.emit(AppEvent::PhonesUpdated { phones: list });
        }
    }

    /// 通知所有进行中的会话立即收尾（用户点了「断开」）。
    ///
    /// 用 `send_replace` 而不是 `send`：`send` 在没有接收者时会失败且不更新值；
    /// 这里必须保证代次一定递增。
    pub fn request_session_stop(&self) {
        let next = self.session_cancel.borrow().wrapping_add(1);
        self.session_cancel.send_replace(next);
    }

    /// 订阅会话停止信号（拿到当前代次作为基准，之后的变化才算「新断开」）。
    pub fn subscribe_session_stop(&self) -> watch::Receiver<u64> {
        self.session_cancel.subscribe()
    }

    /// 注入 Tauri 的 AppHandle（在 setup 阶段调用）。
    pub async fn attach_app(&self, app: tauri::AppHandle) {
        *self.app_handle.write().await = Some(app);
    }

    /// 发送事件给所有订阅者（内部 broadcast + Tauri IPC）。
    ///
    /// # 必须同时发两路
    ///
    /// | 通道 | 谁消费 |
    /// |---|---|
    /// | tokio `broadcast` | 进程内部订阅者（测试等） |
    /// | Tauri `app.emit()` | **前端**（`listen("linkcast://xxx")`） |
    ///
    /// 之前只发了 broadcast，前端什么也收不到，
    /// 表现为「后端日志正常、界面一片空白」。
    pub fn emit(&self, event: AppEvent) {
        // 1. 内部广播（失败没关系，可能没有订阅者）
        let _ = self.events.send(event.clone());

        // 2. 推给前端。事件名必须与 `apps/desktop/src/lib/api.ts` 里
        //    `listen("linkcast://...")` 的名称**逐字一致**。
        if let Some(app) = self.app_handle.try_read().ok().and_then(|g| g.clone()) {
            let _ = match &event {
                AppEvent::PhonesUpdated { phones } => {
                    app.emit("linkcast://phones-updated", &event)
                }
                AppEvent::SessionChanged { .. } => {
                    app.emit("linkcast://session-changed", &event)
                }
                AppEvent::PairingCodeChanged { .. } => {
                    app.emit("linkcast://pairing-code-changed", &event)
                }
                AppEvent::Stats { .. } => app.emit("linkcast://stats", &event),
                AppEvent::Log { .. } => app.emit("linkcast://log", &event),
                AppEvent::EnvironmentChecked { .. } => {
                    app.emit("linkcast://environment-checked", &event)
                }
                AppEvent::PipelineStats { .. } => {
                    app.emit("linkcast://pipeline-stats", &event)
                }
            };
        } else {
            // AppHandle 还没注入（启动早期），只走内部广播。
            // 这是正常的：此时前端也还没开始监听。
            log::trace!("AppHandle 未就绪，事件仅走内部广播");
        }
    }

    pub async fn set_session(&self, state: SessionState) {
        *self.session.write().await = state.clone();
        self.emit(AppEvent::SessionChanged { state: state.clone() });
        // 会话回到空闲/已断开时，手机列表里的 busy 标记也要复位，
        // 否则界面会一直显示「连接中」，并影响下一次等待回连的判断。
        if matches!(state, SessionState::Idle | SessionState::Disconnected { .. }) {
            self.clear_busy_phones().await;
        }
    }

    /// 手机广播是否应保留已有的 `busy=true`。
    ///
    /// 手机端目前所有广播都写死 `busy=false`；若在「已配对、正在协商」的
    /// 短窗口里刚好收到一帧广播，`upsert_phone` 会把刚写入的 `busy=true`
    /// 覆盖掉，导致 `wait_for_phone_attach` 误判手机没连回来。
    /// 会话进行中（Connecting / Negotiating / Streaming）时保留已有 busy。
    pub async fn should_preserve_busy(&self, device_id: &str) -> bool {
        let existing_busy = {
            let phones = self.phones.read().await;
            phones.get(device_id).map(|p| p.busy).unwrap_or(false)
        };
        if !existing_busy {
            return false;
        }
        let active = !matches!(
            *self.session.read().await,
            SessionState::Idle | SessionState::Disconnected { .. }
        );
        active
    }

    pub async fn upsert_phone(&self, phone: DiscoveredPhone) {
        let mut phones = self.phones.write().await;
        // 真实设备接入后，移除同地址的「数据线」合成占位，避免列表出现两台设备
        if !phone.wired {
            phones.retain(|_, p| !(p.wired && p.address == phone.address));
        }
        phones.insert(phone.device.id.clone(), phone);
        let list = Self::sorted_phones(&phones);
        drop(phones);
        self.emit(AppEvent::PhonesUpdated { phones: list });
    }

    /// 列表里是否存在该地址的数据线设备（真实设备或合成占位）。
    pub async fn is_wired_address(&self, address: &str) -> bool {
        self.phones
            .read()
            .await
            .values()
            .any(|p| p.wired && p.address == address)
    }

    /// 根据 USB 网络共享网卡状态同步「数据线手机」占位条目。
    ///
    /// - 检测到共享网卡且尚未有真实设备接入：插入 / 刷新一条
    ///   `wired:<网关IP>` 的合成设备（名称标示数据线），用户点击它即可发起连接；
    /// - 真实设备已经通过该地址接入：删除合成占位，不再重复显示；
    /// - 数据线拔出 / 关闭共享：删除所有合成占位。
    pub async fn sync_wired_phone(&self, tether: Option<crate::net::UsbTether>) {
        let mut phones = self.phones.write().await;
        let mut changed = false;
        let now = now_ms();

        match tether {
            Some(t) => {
                let gw = t.gateway_ip.to_string();
                let addr = format!("{gw}:{}", linkcast_core::protocol::SIGNALING_PORT);
                let id = format!("wired:{gw}");

                let real_with_addr = phones
                    .iter()
                    .any(|(k, p)| !k.starts_with("wired:") && p.address == addr);

                let stale: Vec<String> = phones
                    .keys()
                    .filter(|k| k.starts_with("wired:") && (**k != id || real_with_addr))
                    .cloned()
                    .collect();
                for k in stale {
                    phones.remove(&k);
                    changed = true;
                }

                if !real_with_addr {
                    match phones.get_mut(&id) {
                        Some(p) => {
                            p.last_seen_ms = now;
                            p.address = addr;
                            if p.busy {
                                p.busy = false;
                                changed = true;
                            }
                        }
                        None => {
                            let device = DeviceInfo {
                                id: id.clone(),
                                name: "数据线连接的手机".into(),
                                role: linkcast_core::protocol::Role::Phone,
                                capabilities: linkcast_core::protocol::Capabilities::phone(),
                                platform: "android".into(),
                                app_version: "usb".into(),
                                protocol_version: linkcast_core::protocol::PROTOCOL_VERSION,
                            };
                            phones.insert(
                                id,
                                DiscoveredPhone {
                                    address: addr,
                                    device,
                                    requires_pairing: true,
                                    busy: false,
                                    last_seen_ms: now,
                                    wired: true,
                                },
                            );
                            changed = true;
                        }
                    }
                }
            }
            None => {
                let stale: Vec<String> = phones
                    .keys()
                    .filter(|k| k.starts_with("wired:"))
                    .cloned()
                    .collect();
                for k in stale {
                    phones.remove(&k);
                    changed = true;
                }
            }
        }

        let list = if changed {
            Some(Self::sorted_phones(&phones))
        } else {
            None
        };
        drop(phones);
        if let Some(phones) = list {
            self.emit(AppEvent::PhonesUpdated { phones });
        }
    }

    /// 清理超过 `max_age_ms` 未广播的手机。
    pub async fn prune_stale_phones(&self, max_age_ms: u64, now_ms: u64) {
        let mut phones = self.phones.write().await;
        let before = phones.len();
        phones.retain(|_, p| now_ms.saturating_sub(p.last_seen_ms) < max_age_ms);
        let changed = before != phones.len();
        let list = Self::sorted_phones(&phones);
        drop(phones);
        if changed {
            self.emit(AppEvent::PhonesUpdated { phones: list });
        }
    }

    pub async fn phone_list(&self) -> Vec<DiscoveredPhone> {
        let phones = self.phones.read().await;
        Self::sorted_phones(&phones)
    }

    /// 最近出现的手机排在前面。
    fn sorted_phones(map: &HashMap<String, DiscoveredPhone>) -> Vec<DiscoveredPhone> {
        let mut list: Vec<_> = map.values().cloned().collect();
        list.sort_by_key(|a| std::cmp::Reverse(a.last_seen_ms));
        list
    }

    /// 记录一次延迟样本，返回当前应使用的档位描述。
    pub async fn record_latency(&self, ms: f32, thermal: u8) -> (String, VideoProfile) {
        let mut ctrl = self.adaptive.lock().await;
        let tier = ctrl.sample(ms, ThermalLevel::from_raw(thermal));
        let profile = ctrl.profile();
        let name = match tier {
            linkcast_core::latency::Tier::Smooth => "smooth".to_string(),
            linkcast_core::latency::Tier::Normal => "normal".to_string(),
            linkcast_core::latency::Tier::Floor => "floor".to_string(),
        };
        (name, profile)
    }

    pub async fn latency_summary(&self) -> (f32, f32) {
        let ctrl = self.adaptive.lock().await;
        (ctrl.mean_latency(), ctrl.p95_latency())
    }
}

/// 等待会话被要求停止（`baseline` 之后代次发生变化）。
///
/// 一直没人点「断开」就永远不会返回，配合 `tokio::select!` 使用。
pub async fn wait_session_stop(rx: &mut watch::Receiver<u64>, baseline: u64) {
    loop {
        if *rx.borrow_and_update() != baseline {
            return;
        }
        if rx.changed().await.is_err() {
            // 发送端被释放（应用退出）：同样视为停止
            return;
        }
    }
}

/// 当前 Unix 毫秒时间戳。
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod attach_diag_tests {
    use super::*;
    use linkcast_core::protocol::{Capabilities, Role};

    #[test]
    fn attach_summary_distinguishes_no_tcp_vs_handshake_failure() {
        let state = AppState::new(
            DeviceInfo::new("测试电脑", Role::Desktop, Capabilities::desktop()),
            "123456".into(),
        );

        // 还没收到任何 TCP 接入：应明确提示没连回来
        let s = state.attach_summary();
        assert!(s.contains("未收到手机连回"), "unexpected: {s}");

        // 收到 TCP 接入但握手失败：应带上地址与失败原因
        state.note_attach_accept("192.168.1.50:41000");
        state.note_attach_result("接入握手中断：配对码验证失败: Mismatch");
        let s = state.attach_summary();
        assert!(s.contains("192.168.1.50:41000"), "unexpected: {s}");
        assert!(s.contains("配对码验证失败"), "unexpected: {s}");
    }

    #[tokio::test]
    async fn discovery_refresh_keeps_busy_only_during_active_session() {
        let state = AppState::new(
            DeviceInfo::new("测试电脑", Role::Desktop, Capabilities::desktop()),
            "123456".into(),
        );

        let mut phone = DeviceInfo::new("测试手机", Role::Phone, Capabilities::phone());
        phone.id = "phone-1".into();
        let make_phone = |busy: bool| DiscoveredPhone {
            device: phone.clone(),
            address: "192.168.1.50:47130".into(),
            requires_pairing: true,
            busy,
            last_seen_ms: now_ms(),
            wired: false,
        };

        // 未连接时广播保持 busy=false
        state.upsert_phone(make_phone(false)).await;
        assert!(!state.should_preserve_busy("phone-1").await);

        // 配对成功后写入 busy=true，此时广播里的 busy=false 不能把它冲掉
        state
            .set_session(SessionState::Connecting {
                phone_name: "测试手机".into(),
            })
            .await;
        state.upsert_phone(make_phone(true)).await;
        assert!(state.should_preserve_busy("phone-1").await);

        // 会话结束回到 Disconnected 时，busy 必须复位
        state
            .set_session(SessionState::Disconnected {
                reason: "超时".into(),
            })
            .await;
        let phones = state.phone_list().await;
        assert_eq!(phones.len(), 1);
        assert!(!phones[0].busy, "busy 应在会话结束后复位");
        assert!(!state.should_preserve_busy("phone-1").await);
    }

    #[tokio::test]
    async fn wired_tether_synthesizes_and_removes_phone_card() {
        let state = AppState::new(
            DeviceInfo::new("测试电脑", Role::Desktop, Capabilities::desktop()),
            "123456".into(),
        );
        let tether = || crate::net::UsbTether {
            adapter: "以太网 3".into(),
            description: "Remote NDIS based Internet Sharing Device".into(),
            local_ip: "192.168.42.100".parse().unwrap(),
            gateway_ip: "192.168.42.129".parse().unwrap(),
        };

        state.sync_wired_phone(Some(tether())).await;
        let list = state.phone_list().await;
        assert_eq!(list.len(), 1);
        assert!(list[0].wired);
        assert_eq!(list[0].device.id, "wired:192.168.42.129");
        assert_eq!(list[0].address, "192.168.42.129:47120");
        assert!(list[0].device.name.contains("数据线"));

        // 重复轮询不产生重复条目
        state.sync_wired_phone(Some(tether())).await;
        assert_eq!(state.phone_list().await.len(), 1);
        assert!(state.is_wired_address("192.168.42.129:47120").await);

        // 真实设备通过同一地址接入：合成占位被替换
        let mut real = DeviceInfo::new("真机", Role::Phone, Capabilities::phone());
        real.id = "phone-real".into();
        state
            .upsert_phone(DiscoveredPhone {
                device: real,
                address: "192.168.42.129:47120".into(),
                requires_pairing: true,
                busy: true,
                last_seen_ms: now_ms(),
                wired: true,
            })
            .await;
        state.sync_wired_phone(Some(tether())).await;
        let list = state.phone_list().await;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].device.id, "phone-real");

        // 拔出数据线：合成占位移除（真实设备留给 prune）
        state.sync_wired_phone(None).await;
        let list = state.phone_list().await;
        assert!(list.iter().all(|p| !p.device.id.starts_with("wired:")));
    }
}
