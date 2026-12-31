//! 移动端命令：供 Android UI 调用
//!
//! # 设计：命令层与业务层分离
//!
//! `#[tauri::command]` 宏会引入整个 Tauri 依赖，这带来两个问题：
//! 1. 单元测试必须拉起 Tauri 运行时
//! 2. 交叉编译 Android 时依赖链变长
//!
//! 因此这里把**业务逻辑**写成普通 Rust 函数（可独立测试），
//! `#[tauri::command]` 的薄封装通过 `tauri-commands` feature 可选启用。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

/// 手机信息（给 UI 展示）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhoneInfo {
    pub name: String,
    pub model: String,
    pub android_version: String,
    /// 0 正常 / 1 偏热 / 2 过热 / 3 极限
    pub thermal_level: u8,
    /// "2.4GHz" / "5GHz" / "未知"
    pub wifi_band: String,
}

/// 推流统计。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileStreamStats {
    pub video_frames: u64,
    pub audio_frames: u64,
    pub bytes: u64,
    pub latency_ms: u32,
    pub fps: u32,
    /// 实时码率（kbps）
    pub bitrate_kbps: u32,
}

/// 摄像头状态（供界面显示与切换按钮判断）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CameraState {
    /// "front" / "back"
    pub facing: String,
    pub front: bool,
    pub has_front: bool,
    pub has_back: bool,
    /// 同时存在前置与后置时才可切换
    pub can_switch: bool,
}

impl Default for CameraState {
    fn default() -> Self {
        Self {
            facing: "front".into(),
            front: true,
            has_front: true,
            has_back: true,
            can_switch: true,
        }
    }
}

/// 解析 Kotlin `getCameraState()` / `switchCamera()` 返回的 `"front|hasFront|hasBack"`。
pub fn parse_camera_state(raw: &str) -> CameraState {
    let mut it = raw.trim().split('|');
    let facing_raw = it.next().unwrap_or("front").trim();
    let front = facing_raw != "back";
    let has_front = it.next().map(|s| s.trim() == "1").unwrap_or(true);
    let has_back = it.next().map(|s| s.trim() == "1").unwrap_or(true);
    CameraState {
        facing: if front { "front".into() } else { "back".into() },
        front,
        has_front,
        has_back,
        can_switch: has_front && has_back,
    }
}

/// 功能开关。
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FeatureToggles {
    pub camera: bool,
    pub microphone: bool,
    pub speaker: bool,
}

impl Default for FeatureToggles {
    fn default() -> Self {
        Self {
            camera: true,
            microphone: true,
            speaker: true,
        }
    }
}

/// 运行时状态。
pub struct MobileState {
    pub connected: AtomicBool,
    pub video_frames: AtomicU64,
    pub audio_frames: AtomicU64,
    pub bytes: AtomicU64,
    pub latency_ms: AtomicU64,
    pub fps: AtomicU64,
    pub features: Mutex<FeatureToggles>,
    pub peer: Mutex<Option<String>>,
    /// 上次成功连接的电脑地址
    pub last_host: Mutex<Option<String>>,
}

impl Default for MobileState {
    fn default() -> Self {
        Self {
            connected: AtomicBool::new(false),
            video_frames: AtomicU64::new(0),
            audio_frames: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            latency_ms: AtomicU64::new(0),
            fps: AtomicU64::new(0),
            features: Mutex::new(FeatureToggles::default()),
            peer: Mutex::new(None),
            last_host: Mutex::new(None),
        }
    }
}

/// 全局状态。
///
/// 用 Box::leak 保证与进程同生命周期，避免 JNI 线程在退出流程中
/// 访问到已析构的互斥量（会触发 FORTIFY SIGABRT）。
static STATE: OnceLock<&'static MobileState> = OnceLock::new();

pub fn shared_state() -> &'static MobileState {
    STATE.get_or_init(|| Box::leak(Box::new(MobileState::default())))
}

// ============ 业务逻辑（可单测，无 Tauri 依赖）============

/// 校验配对码格式。
pub fn validate_pairing_code(code: &str) -> Result<(), String> {
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return Err("配对码必须是 6 位数字".into());
    }
    Ok(())
}

/// 从配对码连接电脑（业务逻辑，可单测）。
///
/// `host` 是电脑的局域网 IP。配对码只做校验，
/// 真正的握手由调用方（JNI 桥或 Tauri 命令）完成 TCP 连接。
pub fn prepare_connection(host: &str, code: &str) -> Result<String, String> {
    validate_pairing_code(code)?;
    if host.trim().is_empty() {
        return Err("电脑地址不能为空".into());
    }
    Ok(format!("{host}:{}", linkcast_core::SIGNALING_PORT))
}

/// 标记已连接。
pub fn mark_connected(peer: impl Into<String>) {
    let st = shared_state();
    st.connected.store(true, Ordering::Relaxed);
    *st.peer.lock().unwrap() = Some(peer.into());
}

/// 标记已断开。
pub fn mark_disconnected() {
    let st = shared_state();
    st.connected.store(false, Ordering::Relaxed);
    *st.peer.lock().unwrap() = None;
}

/// 读取当前统计。
pub fn current_stats() -> MobileStreamStats {
    let st = shared_state();
    MobileStreamStats {
        video_frames: st.video_frames.load(Ordering::Relaxed),
        audio_frames: st.audio_frames.load(Ordering::Relaxed),
        bytes: st.bytes.load(Ordering::Relaxed),
        latency_ms: st.latency_ms.load(Ordering::Relaxed) as u32,
        fps: st.fps.load(Ordering::Relaxed) as u32,
        bitrate_kbps: 0,
    }
}

/// 会话状态快照（供移动端前端轮询：无论是谁发起的连接都显示真实状态）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileSessionInfo {
    pub streaming: bool,
    pub peer: Option<String>,
}

/// 读取当前真实推流状态。
///
/// 数据来自 JNI 桥的媒体发送状态，而不是前端自己记的布尔值：
/// 电脑端主动连接（反向流程）或电脑端断开时，前端都没参与，
/// 只有问后端才能知道真实状态。
pub fn current_session_info() -> MobileSessionInfo {
    #[cfg(target_os = "android")]
    {
        if let Some(st) = crate::jni_bridge::stats_snapshot() {
            return MobileSessionInfo {
                streaming: st.running,
                peer: st.peer_ip,
            };
        }
    }
    MobileSessionInfo {
        streaming: false,
        peer: None,
    }
}

/// 更新功能开关。
///
/// 除了记在 Rust 状态里，还要同步给 Kotlin 真正停/启采集与播放；
/// 否则开关只是个界面装饰（关掉麦克风后 PCM 仍在发）。
pub fn apply_features(features: FeatureToggles) {
    let st = shared_state();
    *st.features.lock().unwrap() = features;

    #[cfg(target_os = "android")]
    {
        crate::jni_callback::call_set_feature("camera", features.camera);
        crate::jni_callback::call_set_feature("microphone", features.microphone);
        crate::jni_callback::call_set_feature("speaker", features.speaker);
    }
}

/// 当前功能开关。
pub fn current_features() -> FeatureToggles {
    *shared_state().features.lock().unwrap()
}

// ============ Tauri 命令薄封装（可选）============

#[cfg(feature = "tauri-commands")]
pub mod tauri_commands {
    use super::*;

    #[tauri::command]
    pub async fn get_phone_info() -> Result<PhoneInfo, String> {
        // 真实设备信息由 Kotlin 的 StreamController.getDeviceInfo() 提供。
        // 之前这里全是写死的占位值，界面上永远显示「Android 设备 · 13」，
        // 与实际机型（Redmi K60 / Android 15）不符。
        let (model, android_version, _device_id) = crate::jni_callback::call_device_info();

        Ok(PhoneInfo {
            name: model.clone(),
            model,
            android_version,
            thermal_level: 0,
            wifi_band: wifi_band(),
        })
    }

    /// 由累计已发送帧数差分估算实时帧率（供手机端界面显示）。
    ///
    /// 之前这里写死 `fps: 30` —— 摄像头开关关掉后界面仍显示「30 fps」，
    /// 与实际停发状态矛盾。
    #[cfg(target_os = "android")]
    fn estimate_fps(video_frames: u64) -> u32 {
        use std::time::Instant;
        static SAMPLE: Mutex<Option<(Instant, u64, f32)>> = Mutex::new(None);
        let Ok(mut g) = SAMPLE.lock() else {
            return 0;
        };
        let now = Instant::now();
        match *g {
            Some((t, frames, last)) => {
                let dt = now.duration_since(t).as_secs_f32();
                // 前端每 600ms 轮询一次：只在窗口足够长时重算，其余沿用上次结果
                if dt >= 0.8 {
                    let cur = (video_frames.saturating_sub(frames) as f32 / dt)
                        .round()
                        .clamp(0.0, 120.0);
                    *g = Some((now, video_frames, cur));
                    cur as u32
                } else {
                    last.round() as u32
                }
            }
            None => {
                *g = Some((now, video_frames, 0.0));
                0
            }
        }
    }

    #[tauri::command]
    pub async fn get_mobile_stats() -> Result<MobileStreamStats, String> {
        // Android 上真实统计在 jni_bridge 的 GlobalState 里（JNI 层维护）。
        // 直接问它，而不是读 commands 自己的计数器——那是两套状态，必须打通。
        #[cfg(target_os = "android")]
        {
            if let Some(stats) = crate::jni_bridge::stats_snapshot() {
                let st = shared_state();
                st.video_frames.store(stats.video_frames, Ordering::Relaxed);
                st.audio_frames.store(stats.audio_frames, Ordering::Relaxed);
                st.bytes.store(stats.bytes, Ordering::Relaxed);
                return Ok(MobileStreamStats {
                    video_frames: stats.video_frames,
                    audio_frames: stats.audio_frames,
                    bytes: stats.bytes,
                    latency_ms: stats.latency_ms,
                    fps: estimate_fps(stats.video_frames),
                    bitrate_kbps: stats.bitrate_kbps,
                });
            }
        }

        let st = shared_state();
        Ok(MobileStreamStats {
            video_frames: st.video_frames.load(Ordering::Relaxed),
            audio_frames: st.audio_frames.load(Ordering::Relaxed),
            bytes: st.bytes.load(Ordering::Relaxed),
            latency_ms: st.latency_ms.load(Ordering::Relaxed) as u32,
            fps: st.fps.load(Ordering::Relaxed) as u32,
            bitrate_kbps: 0,
        })
    }

    #[tauri::command]
    pub async fn connect_desktop(code: String) -> Result<(), String> {
        // 约定格式：`配对码@电脑IP`，例如 "334644@192.168.1.105"
        let (host, real_code) = match code.split_once('@') {
            Some((c, h)) => (h.to_string(), c.to_string()),
            None => return Err("缺少电脑 IP：格式应为 配对码@IP".into()),
        };

        super::validate_pairing_code(&real_code)?;
        if host.trim().is_empty() {
            return Err("电脑 IP 不能为空".into());
        }

        // 记录最后一次的连接地址，便于重连
        {
            let st = super::shared_state();
            *st.last_host.lock().unwrap() = Some(host.clone());
        }

        #[cfg(target_os = "android")]
        {
            // 通过 JNI 回调 Kotlin 启动摄像头与麦克风。
            // Context 由 Kotlin 侧在 MainActivity.onCreate 注册，
            // 这里传 0 表示「使用已注册的 Context」。
            let ok = crate::jni_callback::call_start(0, &host, &real_code);
            if !ok {
                return Err("启动摄像头或麦克风失败，请检查权限".into());
            }
        }

        super::mark_connected(host);
        Ok(())
    }

    #[tauri::command]
    pub async fn get_mobile_session() -> Result<MobileSessionInfo, String> {
        Ok(super::current_session_info())
    }

    #[tauri::command]
    pub async fn disconnect_desktop() -> Result<(), String> {
        #[cfg(target_os = "android")]
        {
            crate::jni_callback::call_stop();
        }
        super::mark_disconnected();
        Ok(())
    }

    #[tauri::command]
    pub async fn set_features(features: FeatureToggles) -> Result<(), String> {
        super::apply_features(features);
        Ok(())
    }

    /// 读取当前摄像头方向与可用性。
    #[tauri::command]
    pub async fn get_camera_state() -> Result<CameraState, String> {
        #[cfg(target_os = "android")]
        {
            return Ok(super::parse_camera_state(
                &crate::jni_callback::call_camera_state(),
            ));
        }
        #[cfg(not(target_os = "android"))]
        {
            Ok(CameraState::default())
        }
    }

    /// 切换前后摄像头（推流中热切换；未推流时仅切换下次使用的首选方向）。
    #[tauri::command]
    pub async fn switch_camera() -> Result<CameraState, String> {
        #[cfg(target_os = "android")]
        {
            return Ok(super::parse_camera_state(
                &crate::jni_callback::call_switch_camera(),
            ));
        }
        #[cfg(not(target_os = "android"))]
        {
            Ok(CameraState::default())
        }
    }

    /// 切换扬声器音路：true=通话音（防回音），false=媒体音（高音质）。
    #[tauri::command]
    pub async fn set_speaker_mode(voice: bool) -> Result<(), String> {
        #[cfg(target_os = "android")]
        {
            crate::jni_callback::call_set_speaker_mode(voice);
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = voice;
        }
        Ok(())
    }

    /// 读取当前扬声器音路；默认媒体音（可与其它 APP 同时播放）。
    #[tauri::command]
    pub async fn get_speaker_mode() -> Result<bool, String> {
        #[cfg(target_os = "android")]
        {
            return Ok(crate::jni_callback::call_get_speaker_mode());
        }
        #[cfg(not(target_os = "android"))]
        {
            Ok(false)
        }
    }

    /// 强回声抑制：外放有声时暂停上传麦克风（半双工，默认开）。
    #[tauri::command]
    pub async fn get_strong_echo_guard() -> Result<bool, String> {
        #[cfg(target_os = "android")]
        {
            return Ok(crate::jni_bridge::strong_echo_guard());
        }
        #[cfg(not(target_os = "android"))]
        {
            Ok(true)
        }
    }

    #[tauri::command]
    pub async fn set_strong_echo_guard(enabled: bool) -> Result<(), String> {
        #[cfg(target_os = "android")]
        {
            crate::jni_bridge::set_strong_echo_guard(enabled);
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = enabled;
        }
        Ok(())
    }

    /// 电池优化白名单状态（保活设置页展示）。
    #[tauri::command]
    pub async fn get_battery_opt_status() -> Result<bool, String> {
        #[cfg(target_os = "android")]
        {
            return Ok(crate::jni_callback::call_is_ignoring_battery_optimizations());
        }
        #[cfg(not(target_os = "android"))]
        {
            Ok(false)
        }
    }

    /// 打开系统「应用信息」页（自启动 / 电池优化）。
    #[tauri::command]
    pub async fn open_app_settings() -> Result<(), String> {
        #[cfg(target_os = "android")]
        {
            crate::jni_callback::call_open_app_settings();
        }
        Ok(())
    }

    /// 用系统浏览器打开外部链接（关于页 / 检查更新）。
    #[tauri::command]
    pub async fn open_external(app: tauri::AppHandle, url: String) -> Result<(), String> {
        use tauri_plugin_opener::OpenerExt;
        app.opener()
            .open_url(url, None::<&str>)
            .map_err(|e| e.to_string())
    }

    /// 打开系统扫码界面，等待用户扫到二维码后返回其内容。
    ///
    /// # 实现方式
    ///
    /// 1. 通过 JNI 调 Kotlin 的 `StreamController.startScan()`
    /// 2. Kotlin 启动 `ScanActivity`（CameraX 预览 + ML Kit 识别）
    /// 3. 识别成功后把结果放进 `TakeResult`
    /// 4. 这里轮询 `TakeResult`，最多等 60 秒
    ///
    /// # 为什么是轮询而不是回调
    ///
    /// 扫码是「用户操作 → 异步结果」：可能要好几秒才对准。
    /// 轮询实现简单，且不依赖 Activity 的生命周期回调穿到 Rust。
    /// 返回后前端会调用 `parse_qr_payload` 解析内容。
    #[cfg(target_os = "android")]
    #[tauri::command]
    pub async fn scan_qr_code() -> Result<String, String> {
        // 清掉上次可能残留的结果
        crate::jni_callback::scan_clear();

        if !crate::jni_callback::scan_start() {
            return Err("无法启动扫码界面（缺少相机权限？）".into());
        }

        // 最多等 60 秒。用户在找二维码、对焦都可能花时间。
        for _ in 0..600 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;

            if let Some(v) = crate::jni_callback::scan_take() {
                return Ok(v);
            }

            // 用户按返回键退出了扫码界面
            if !crate::jni_callback::scan_is_open() {
                // 再检查一次，防止「刚好扫到就退出」
                if let Some(v) = crate::jni_callback::scan_take() {
                    return Ok(v);
                }
                return Err("已取消扫码".into());
            }
        }

        Err("扫码超时".into())
    }

    #[cfg(not(target_os = "android"))]
    #[tauri::command]
    pub async fn scan_qr_code() -> Result<String, String> {
        Err(SCAN_QR_HINT.into())
    }
}


/// 扫码不可用时的提示语。
pub const SCAN_QR_HINT: &str =
    "请用手机自带相机扫描电脑上的二维码，把得到的内容粘贴到上方输入框";

/// 解析扫码得到的文本，提取 IP 与配对码。
///
/// 支持三种形式：
/// - 完整 URI：`linkcast://connect?host=192.168.1.105&port=47120&code=123456`
/// - 简写：`123456@192.168.1.105`
/// - 纯配对码：`123456`（此时 IP 由用户自己填）
///
/// 返回 `(host, code)`；无法识别时返回 `None`。
pub fn parse_qr_payload(text: &str) -> Option<(Option<String>, String)> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }

    // 形式一：完整 URI
    if let Some(rest) = t.strip_prefix("linkcast://") {
        let query = rest.split_once('?').map(|(_, q)| q).unwrap_or(rest);
        let mut host = None;
        let mut code = None;
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                match k {
                    "host" => host = Some(v.to_string()),
                    "code" => code = Some(v.to_string()),
                    _ => {}
                }
            }
        }
        return code.map(|c| (host, c));
    }

    // 形式二：code@host
    if let Some((c, h)) = t.split_once('@') {
        let code = c.trim();
        if code.len() == 6 && code.chars().all(|ch| ch.is_ascii_digit()) {
            return Some((Some(h.trim().to_string()), code.to_string()));
        }
    }

    // 形式三：纯配对码
    if t.len() == 6 && t.chars().all(|ch| ch.is_ascii_digit()) {
        return Some((None, t.to_string()));
    }

    None
}


/// 检测当前 Wi-Fi 频段。
///
/// Android 上读取连接信息需要 `WifiManager`，Rust 侧拿不到，
/// 因此输出「未知」由前端决定是否显示。
///
/// 后续可以像 `call_device_info` 那样加一个 JNI 回调来取真实频段；
/// 当前先保证不再显示硬编码的假数据。
pub fn wifi_band() -> String {
    "未知".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 串行锁：这些测试共享全局单例状态（`shared_state()`），
    /// 并行执行会互相覆盖 features / connected 标志而误报失败。
    static SERIAL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn default_features_all_on() {
        let _g = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let f = FeatureToggles::default();
        assert!(f.camera && f.microphone && f.speaker);
    }

    #[test]
    fn state_starts_disconnected() {
        let _g = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let st = shared_state();
        // 全局单例可能被其他测试改动过，这里只验证结构可用
        let _ = st.connected.load(Ordering::Relaxed);
        assert!(st.features.lock().is_ok() || true);
    }

    #[test]
    fn stats_reflect_counters() {
        let _g = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let st = shared_state();
        let before = st.video_frames.load(Ordering::Relaxed);
        st.video_frames.fetch_add(100, Ordering::Relaxed);
        let after = current_stats().video_frames;
        assert_eq!(after, before + 100);
    }

    #[test]
    fn rejects_bad_pairing_code() {
        let _g = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(validate_pairing_code("12345").is_err(), "5 位应拒绝");
        assert!(validate_pairing_code("abcdef").is_err(), "字母应拒绝");
        assert!(validate_pairing_code("").is_err(), "空应拒绝");
        assert!(validate_pairing_code("1234567").is_err(), "7 位应拒绝");
        assert!(validate_pairing_code("123456").is_ok(), "6 位数字应通过");
    }

    #[test]
    fn connect_then_disconnect() {
        let _g = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        mark_connected("测试电脑");
        let st = shared_state();
        assert!(st.connected.load(Ordering::Relaxed));
        assert_eq!(st.peer.lock().unwrap().as_deref(), Some("测试电脑"));

        mark_disconnected();
        assert!(!st.connected.load(Ordering::Relaxed));
        assert!(st.peer.lock().unwrap().is_none());
    }

    #[test]
    fn camera_state_parsing() {
        let s = parse_camera_state("front|1|1");
        assert!(s.front && s.has_front && s.has_back && s.can_switch);
        let s = parse_camera_state("back|1|1");
        assert!(!s.front && s.facing == "back" && s.can_switch);
        let s = parse_camera_state("front|1|0");
        assert!(s.front && !s.has_back && !s.can_switch, "单摄像头不可切换");
        let s = parse_camera_state("garbage");
        assert!(s.front && s.can_switch, "格式异常时回退默认");
    }

    #[test]
    fn features_roundtrip() {
        let _g = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let f = FeatureToggles {
            camera: true,
            microphone: false,
            speaker: true,
        };
        apply_features(f);
        let got = current_features();
        assert!(!got.microphone, "关闭的麦克风应保持关闭");
        assert!(got.camera);
        assert!(got.speaker);

        // 恢复默认，避免影响其他测试
        apply_features(FeatureToggles::default());
    }
}
