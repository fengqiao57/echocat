//! Tauri 命令：前端调用 Rust 的接口
//!
//! 设计原则：命令只做「薄封装」，业务逻辑都在 state / qr / environment 里，
//! 便于单元测试。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager};

use crate::environment::{DownloadLinks, Environment};
use crate::qr;
use crate::settings::CloseAction;
use crate::state::{AppEvent, AppState, DiscoveredPhone, SessionState};

// Tauri 命令的参数类型必须显式写出生命周期，不能用 type alias。
// 这里用宏减少重复。

macro_rules! shared_state {
    () => {
        tauri::State<'_, Arc<AppState>>
    };
}

/// 获取本机信息。
#[tauri::command]
pub async fn get_device_info(state: shared_state!()) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({
        "device": state.device,
        "pairingCode": *state.pairing_code.read().await,
    }))
}

/// 获取本机局域网 IP。
#[tauri::command]
pub async fn get_local_ip() -> Result<String, String> {
    Ok(crate::net::local_ipv4().map(|ip| ip.to_string()).unwrap_or_default())
}

/// 生成配对二维码（SVG + URI）。
#[tauri::command]
pub async fn get_pairing_qr(state: shared_state!()) -> Result<serde_json::Value, String> {
    let code = state.pairing_code.read().await.clone();
    let ip = crate::net::local_ipv4()
        .map(|ip| ip.to_string())
        .ok_or_else(|| "未找到局域网 IP，请检查网络连接".to_string())?;

    let (uri, svg) =
        qr::build_pairing_svg(&ip, &code, &state.device.name).map_err(|e| e.to_string())?;

    Ok(serde_json::json!({
        "uri": uri,
        "svg": svg,
        "ip": ip,
        "code": code,
    }))
}

/// 刷新配对码（用户主动点击「换一个」时）。
#[tauri::command]
pub async fn refresh_pairing_code(
    app: AppHandle,
    state: shared_state!(),
) -> Result<String, String> {
    let code = linkcast_core::protocol::generate_pairing_code();
    *state.pairing_code.write().await = code.clone();
    let _ = app.emit(
        "linkcast://pairing-code-changed",
        AppEvent::PairingCodeChanged { code: code.clone() },
    );
    Ok(code)
}

/// 检查 OBS / VB-Cable 是否已安装。
#[tauri::command]
pub async fn check_environment(app: AppHandle, state: shared_state!()) -> Result<Environment, String> {
    let env = tokio::task::spawn_blocking(crate::environment::check)
        .await
        .map_err(|e| e.to_string())?;

    let _ = app.emit(
        "linkcast://environment-checked",
        AppEvent::EnvironmentChecked {
            obs_camera: env.obs_camera,
            virtual_audio_in: env.virtual_audio_in,
            virtual_audio_out: env.virtual_audio_out,
        },
    );
    let _ = &state;
    Ok(env)
}

/// 打开下载页面（引导用户装 OBS / VB-Cable）。
#[tauri::command]
pub async fn open_download(app: AppHandle, target: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let url = match target.as_str() {
        "obs" => DownloadLinks::OBS,
        "vbcable" => DownloadLinks::VB_CABLE,
        _ => return Err(format!("未知下载目标: {target}")),
    };
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| e.to_string())
}

/// 获取已发现的手机列表。
#[tauri::command]
pub async fn list_phones(state: shared_state!()) -> Result<Vec<DiscoveredPhone>, String> {
    Ok(state.phone_list().await)
}

/// 当前会话状态。
#[tauri::command]
pub async fn get_session(state: shared_state!()) -> Result<SessionState, String> {
    Ok(state.session.read().await.clone())
}

/// 主动连接某台手机。
#[tauri::command]
pub async fn connect_phone(
    app: AppHandle,
    state: shared_state!(),
    device_id: String,
) -> Result<(), String> {
    let phones = state.phones.read().await;
    let phone = phones
        .get(&device_id)
        .cloned()
        .ok_or_else(|| "设备不存在或已离线".to_string())?;
    drop(phones);

    let app_state = state.inner().clone();
    tauri::async_runtime::spawn(async move {
        crate::session::run_session(app, app_state, phone).await;
    });

    Ok(())
}

/// 断开当前连接。
///
/// 不只是改界面状态：
/// 1. 递增停止代次，会话线程（等手机确认 / 信令循环）立刻收尾
/// 2. 信令循环给手机发 `Bye` 并关闭 TCP，手机端随之停止采集/播放
/// 3. 媒体管线、OBS 摄像头输出、下行系统声音采集全部停止
#[tauri::command]
pub async fn disconnect(app: AppHandle, state: shared_state!()) -> Result<(), String> {
    state.request_session_stop();
    state.set_session(SessionState::Idle).await;
    let _ = app.emit(
        "linkcast://log",
        AppEvent::Log {
            level: "info".into(),
            message: "已断开与手机的连接".into(),
        },
    );
    Ok(())
}

/// 前端启动后拉取一次全量状态。
#[tauri::command]
pub async fn bootstrap(app: AppHandle, state: shared_state!()) -> Result<serde_json::Value, String> {
    let code = state.pairing_code.read().await.clone();
    let ip = crate::net::local_ipv4().map(|ip| ip.to_string()).unwrap_or_default();
    let session = state.session.read().await.clone();
    let phones = state.phone_list().await;
    let _ = app;
    Ok(serde_json::json!({
        "device": state.device,
        "pairingCode": code,
        "localIp": ip,
        "session": session,
        "phones": phones,
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

/// 获取统计数据（延迟 / 帧率）。
#[tauri::command]
pub async fn get_stats(state: shared_state!()) -> Result<serde_json::Value, String> {
    let (mean, p95) = state.latency_summary().await;
    Ok(serde_json::json!({
        "latencyMs": mean,
        "p95Ms": p95,
    }))
}

/// 前端自检：接收渲染状态并落盘，用于无截图环境确认 UI 状态。
#[tauri::command]
pub async fn report_probe(payload: serde_json::Value) -> Result<(), String> {
    if !crate::probe::probe_enabled() {
        return Ok(());
    }
    crate::probe::write_probe(&payload).map_err(|e| e.to_string())
}

/// 环境安装互斥：自动安装与手动点击不能同时跑两个 UAC / 驱动安装。
static ENV_INSTALLING: AtomicBool = AtomicBool::new(false);

struct InstallGuard;

impl InstallGuard {
    fn acquire() -> Result<Self, String> {
        if ENV_INSTALLING.swap(true, Ordering::SeqCst) {
            Err("内置运行环境正在安装，请稍候…".into())
        } else {
            Ok(InstallGuard)
        }
    }
}

impl Drop for InstallGuard {
    fn drop(&mut self) {
        ENV_INSTALLING.store(false, Ordering::SeqCst);
    }
}

/// 获取首次使用引导清单。
///
/// 步骤顺序固定：装 OBS → 装 VB-Cable → 同一 Wi-Fi → 连接手机。
/// 「同一 Wi-Fi」和「连接手机」用发现/会话状态推断。
#[tauri::command]
pub async fn get_onboarding(
    state: shared_state!(),
) -> Result<serde_json::Value, String> {
    let env = tokio::task::spawn_blocking(crate::environment::check_cached)
        .await
        .map_err(|e| e.to_string())?;

    let phone_seen = !state.phones.read().await.is_empty();
    let phone_connected = matches!(
        state.session.read().await.clone(),
        SessionState::Streaming { .. }
            | SessionState::Connecting { .. }
            | SessionState::Negotiating
    );

    let ob = crate::onboarding::build_onboarding(
        env.obs_camera,
        env.virtual_audio_in && env.virtual_audio_out,
        phone_seen,
        phone_connected,
    );

    serde_json::to_value(ob).map_err(|e| e.to_string())
}

/// 手动安装单个内置运行环境（按钮入口）。
///
/// 与旧实现的区别：
/// - VB-Cable 明确选 `VBCABLE_Setup_x64.exe`（不再随机拿到 32 位版）
/// - 使用官方静默参数：OBS `/S`、VB-Cable `-i -h`
/// - 等安装完成并把结果带回来，不再只弹一个 GUI 就返回
#[tauri::command]
pub async fn install_environment(app: AppHandle, target: String) -> Result<String, String> {
    if !matches!(target.as_str(), "obs" | "vbcable") {
        return Err(format!("未知安装目标: {target}"));
    }

    #[cfg(not(windows))]
    {
        let _ = (&app, &target);
        return Err("仅 Windows 支持安装运行环境".into());
    }

    #[cfg(windows)]
    {
        if !bundled_has_target(&target) {
            // 未内置：打开下载页，让用户自己装
            use tauri_plugin_opener::OpenerExt;
            let url = match target.as_str() {
                "obs" => DownloadLinks::OBS,
                _ => DownloadLinks::VB_CABLE,
            };
            app.opener()
                .open_url(url, None::<&str>)
                .map_err(|e| e.to_string())?;
            return Ok("未找到内置安装包，已打开官方下载页".into());
        }

        let t = target.clone();
        let res = tokio::task::spawn_blocking(move || -> Result<String, String> {
            let _guard = InstallGuard::acquire()?;
            let plan = resolve_install_plan(&[t.as_str()])?;
            let summary = run_install_plan(&plan)?;
            crate::environment::invalidate_cache();
            let env = crate::environment::check();
            let mut msg = format!("{summary}。");
            if t == "obs" && !env.obs_camera {
                msg.push_str("OBS Studio 已安装但尚未检测到，请稍后点「重新检测」。");
            }
            if t == "vbcable" && !(env.virtual_audio_in && env.virtual_audio_out) {
                msg.push_str("VB-Cable 驱动已安装；如系统暂未出现 CABLE 设备，请重启电脑后点「重新检测」。");
            }
            Ok(msg)
        })
        .await
        .map_err(|e| e.to_string())?;
        res
    }
}

/// 首次启动时自动安装缺失的内置运行环境（OBS / VB-Cable）。
///
/// 只在「安装包确实内置了对应安装文件」且「系统检测缺失」时触发；
/// 两个组件合并成一次 UAC 授权，静默安装，不需要用户手动点安装按钮。
/// 返回 `attempted=false` 表示无需安装（轻量版或环境已就绪）。
#[tauri::command]
pub async fn auto_install_bundled_environment(
    app: AppHandle,
) -> Result<serde_json::Value, String> {
    let _ = &app;
    #[cfg(not(windows))]
    {
        return Ok(serde_json::json!({ "attempted": false, "message": "" }));
    }
    #[cfg(windows)]
    {
        let result = tokio::task::spawn_blocking(
            || -> Result<(bool, String), String> {
                let _guard = InstallGuard::acquire()?;
                let Some(dir) = environment_dir() else {
                    return Ok((false, String::new()));
                };
                let has_obs = find_file(&dir, "OBS-Studio", "exe").is_some();
                let has_vb = find_file(&dir, "VBCABLE", "zip").is_some()
                    || find_vbcable_setup(&dir).is_some();
                if !has_obs && !has_vb {
                    return Ok((false, String::new()));
                }

                let env = crate::environment::check();
                let mut targets: Vec<&str> = Vec::new();
                if has_obs && !env.obs_camera {
                    targets.push("obs");
                }
                if has_vb && !(env.virtual_audio_in && env.virtual_audio_out) {
                    targets.push("vbcable");
                }
                if targets.is_empty() {
                    return Ok((false, String::new()));
                }

                let plan = resolve_install_plan(&targets)?;
                let summary = match run_install_plan(&plan) {
                    Ok(s) => s,
                    Err(e) => {
                        crate::environment::invalidate_cache();
                        return Err(e);
                    }
                };
                crate::environment::invalidate_cache();
                let after = crate::environment::check();
                let mut msg = format!("{summary}（已自动完成，无需手动点击）");
                if !after.obs_camera || !(after.virtual_audio_in && after.virtual_audio_out) {
                    msg.push_str("；部分组件需要重启电脑后才会生效，重启后可在「运行环境」点击「重新检测」。");
                }
                Ok((true, msg))
            },
        )
        .await
        .map_err(|e| e.to_string())?;

        let (attempted, message) = result?;
        Ok(serde_json::json!({ "attempted": attempted, "message": message }))
    }
}

/// 打开引导相关的系统界面：OBS 程序 / 声音设置 / Wi-Fi 设置。
#[tauri::command]
pub async fn open_guidance(target: String) -> Result<String, String> {
    match target.as_str() {
        "obs" => {
            let exe = crate::environment::obs_executable()
                .ok_or_else(|| "未检测到 OBS Studio，请先点「安装 OBS」".to_string())?;
            std::process::Command::new(&exe)
                .spawn()
                .map_err(|e| format!("启动 OBS 失败: {e}"))?;
            Ok("已启动 OBS：点右下角「启动虚拟摄像头」，再回来点「重新检测」".into())
        }
        "sound" => {
            open_windows_uri("ms-settings:sound")?;
            Ok("已打开 Windows 声音设置，可在这里确认 CABLE Input / CABLE Output".into())
        }
        "wifi" => {
            open_windows_uri("ms-settings:network-wifi")?;
            Ok("已打开 Wi-Fi 设置：确认手机和电脑连接的是同一个网络；也可用数据线连接手机并开启「USB 网络共享」".into())
        }
        other => Err(format!("未知引导目标: {other}")),
    }
}

fn open_windows_uri(uri: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        std::process::Command::new("explorer")
            .arg(uri)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("打开系统设置失败: {e}"))
    }
    #[cfg(not(windows))]
    {
        let _ = uri;
        Err("仅 Windows 支持".into())
    }
}

/// 是否随包内置了 OBS / VB-Cable 安装文件（设置页用来提示「可离线安装」）。
#[tauri::command]
pub async fn get_bundled_environment() -> Result<serde_json::Value, String> {
    let dir = environment_dir();
    let obs = dir
        .as_deref()
        .and_then(|d| find_file(d, "OBS-Studio", "exe"))
        .is_some();
    let vbcable = dir
        .as_deref()
        .map(|d| find_file(d, "VBCABLE", "zip").is_some() || find_vbcable_setup(d).is_some())
        .unwrap_or(false);

    Ok(serde_json::json!({ "obs": obs, "vbcable": vbcable }))
}

/// 内置安装包目录：优先 exe 同级的 `environment/`，开发时退回源码目录。
fn environment_dir() -> Option<std::path::PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let p = parent.join("environment");
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    let dev = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("environment");
    dev.is_dir().then_some(dev)
}

fn find_file(dir: &std::path::Path, prefix: &str, ext: &str) -> Option<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| {
                    n.starts_with(prefix)
                        && n.to_ascii_lowercase()
                            .ends_with(&format!(".{}", ext.to_ascii_lowercase()))
                })
                .unwrap_or(false)
        })
}

/// 明确优先选择 64 位 VB-Cable 安装程序。
///
/// 驱动包 zip 里同时有 `VBCABLE_Setup.exe` 和 `VBCABLE_Setup_x64.exe`；
/// 旧的 `find_file(prefix="VBCABLE_Setup")` 会按目录顺序随机拿到 32 位版本，
/// 在 64 位 Windows 上安装失败 —— 这就是「声卡安装不上」的直接原因。
fn find_vbcable_setup(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let preferred = if cfg!(target_pointer_width = "64") {
        dir.join("VBCABLE_Setup_x64.exe")
    } else {
        dir.join("VBCABLE_Setup.exe")
    };
    if preferred.is_file() {
        return Some(preferred);
    }
    find_file(dir, "VBCABLE_Setup", "exe")
}

fn bundled_has_target(target: &str) -> bool {
    environment_dir()
        .map(|d| match target {
            "obs" => find_file(&d, "OBS-Studio", "exe").is_some(),
            "vbcable" => {
                find_file(&d, "VBCABLE", "zip").is_some() || find_vbcable_setup(&d).is_some()
            }
            _ => false,
        })
        .unwrap_or(false)
}

/// 解压 VB-Cable 驱动包，返回解压后的 64 位安装程序路径。
#[cfg(windows)]
fn extract_zip(zip: &std::path::Path) -> Result<std::path::PathBuf, String> {
    use std::process::Command;

    let dest = std::env::temp_dir().join("EchoCat-VBCable");
    let _ = std::fs::remove_dir_all(&dest);
    std::fs::create_dir_all(&dest).map_err(|e| format!("创建临时目录失败: {e}"))?;

    let script = format!(
        "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
        zip.display().to_string().replace('\'', "''"),
        dest.display().to_string().replace('\'', "''")
    );
    let status = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .status()
        .map_err(|e| format!("解压失败: {e}"))?;
    if !status.success() {
        return Err("解压 VB-Cable 安装包失败".into());
    }

    find_vbcable_setup(&dest)
        .ok_or_else(|| "解压后没有找到 VBCABLE_Setup_x64.exe".to_string())
}

#[cfg(not(windows))]
fn extract_zip(_zip: &std::path::Path) -> Result<std::path::PathBuf, String> {
    Err("仅 Windows 支持安装 VB-Cable".into())
}

#[cfg(windows)]
struct InstallPlan {
    obs: Option<std::path::PathBuf>,
    /// (安装程序 exe, 工作目录)
    vb: Option<(std::path::PathBuf, std::path::PathBuf)>,
}

#[cfg(windows)]
fn resolve_install_plan(targets: &[&str]) -> Result<InstallPlan, String> {
    let dir = environment_dir().ok_or_else(|| "未找到内置安装包目录".to_string())?;
    let mut plan = InstallPlan {
        obs: None,
        vb: None,
    };
    for &target in targets {
        match target {
            "obs" => {
                let exe = find_file(&dir, "OBS-Studio", "exe")
                    .ok_or_else(|| "未找到内置 OBS 安装程序".to_string())?;
                plan.obs = Some(exe);
            }
            "vbcable" => {
                let file = find_file(&dir, "VBCABLE", "zip")
                    .or_else(|| find_vbcable_setup(&dir))
                    .ok_or_else(|| "未找到内置 VB-Cable 驱动包".to_string())?;
                let is_zip = file
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("zip"))
                    .unwrap_or(false);
                let exe = if is_zip {
                    extract_zip(&file)?
                } else {
                    find_vbcable_setup(file.parent().unwrap_or(&dir)).unwrap_or(file.clone())
                };
                let vb_dir = exe
                    .parent()
                    .map(|p| p.to_path_buf())
                    .ok_or_else(|| "VB-Cable 安装目录无效".to_string())?;
                plan.vb = Some((exe, vb_dir));
            }
            other => return Err(format!("未知安装目标: {other}")),
        }
    }
    Ok(plan)
}

#[cfg(windows)]
fn ps_quote(s: &str) -> String {
    s.replace('\'', "''")
}

/// 用「一次 UAC」跑完 OBS / VB-Cable 的静默安装并等待结束。
///
/// OBS 使用 `/S`；VB-Cable 使用官方静默参数 `-i -h`
/// （`-i` 安装驱动，`-h` 不显示界面）。脚本运行结束后刷新音频服务，
/// 让 CABLE Input / CABLE Output 尽快出现在设备列表里。
#[cfg(windows)]
fn run_install_plan(plan: &InstallPlan) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let pid = std::process::id();
    let script_path = std::env::temp_dir().join(format!("echocat-env-install-{pid}.ps1"));
    let log_path = std::env::temp_dir().join(format!("echocat-env-install-{pid}.log"));

    let mut script = String::from(
        r#"$ErrorActionPreference = 'Continue'
$log = '__LOG__'
Set-Content -LiteralPath $log -Value 'start' -Encoding UTF8
function Note([string]$m) { Add-Content -LiteralPath $log -Value ((Get-Date -Format 'HH:mm:ss') + ' ' + $m) -Encoding UTF8 }
$code = 0
"#,
    );

    if let Some(obs) = &plan.obs {
        script.push_str(
            r#"
$obs = '__OBS__'
if (Test-Path -LiteralPath $obs) {
  Note 'installing OBS Studio (silent)...'
  try {
    $p = Start-Process -FilePath $obs -ArgumentList '/S' -Wait -PassThru
    Note ('OBS exit=' + $p.ExitCode)
    if ($p.ExitCode -ne 0) { $code = 10 }
  } catch {
    Note ('OBS error: ' + $_.Exception.Message)
    $code = 11
  }
}
"#,
        );
    }

    if let Some((exe, _dir)) = &plan.vb {
        script.push_str(
            r#"
$vbExe = '__VBEXE__'
$vbDir = '__VBDIR__'
if (Test-Path -LiteralPath $vbExe) {
  Note 'installing VB-Cable driver (silent)...'
  try {
    # 自愈：之前卸载 VB-Cable 后，SCM 里可能残留 VBAudioVACMME 服务对象
    # （例如配置读取失败时 sc query 返回 2；也可能还能查到但驱动已删）。
    # 此时直接重装会 Add Service 失败，安装器返回 -106。
    # 若服务不存在，sc query 返回 1060，跳过清理。
    $null = & sc.exe query VBAudioVACMME 2>&1
    $vbQuery = $LASTEXITCODE
    if ($vbQuery -ne 1060) {
      Note ('stale VBAudioVACMME service detected (query exit=' + $vbQuery + '), cleaning...')
      $null = & sc.exe stop VBAudioVACMME 2>&1
      Start-Sleep -Milliseconds 200
      & sc.exe delete VBAudioVACMME 2>&1 | Out-Null
      Note ('sc delete VBAudioVACMME exit=' + $LASTEXITCODE)
      Start-Sleep -Milliseconds 500
    }
    $p = Start-Process -FilePath $vbExe -ArgumentList '-i','-h' -WorkingDirectory $vbDir -Wait -PassThru
    Note ('VB-Cable exit=' + $p.ExitCode)
    if ($p.ExitCode -ne 0) {
      $code = 20
      $q = & sc.exe query VBAudioVACMME 2>&1
      Note ('post-failure VBAudioVACMME query exit=' + $LASTEXITCODE + ': ' + (($q | Where-Object { $_ -match '\S' } | Select-Object -First 2) -join ' / '))
    }
  } catch {
    Note ('VB-Cable error: ' + $_.Exception.Message)
    $code = 21
  }
}
"#,
        );
    }

    script.push_str(
        r#"
Start-Sleep -Milliseconds 800
try {
  Restart-Service -Name AudioEndpointBuilder -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 500
  Start-Service -Name Audiosrv -ErrorAction SilentlyContinue
  Note 'audio services refreshed'
} catch {
  Note ('audio service refresh failed: ' + $_.Exception.Message)
}
Note ('done code=' + $code)
exit $code
"#,
    );

    script = script.replace("__LOG__", &ps_quote(&log_path.display().to_string()));
    if let Some(obs) = &plan.obs {
        script = script.replace("__OBS__", &ps_quote(&obs.display().to_string()));
    }
    if let Some((exe, dir)) = &plan.vb {
        script = script.replace("__VBEXE__", &ps_quote(&exe.display().to_string()));
        script = script.replace("__VBDIR__", &ps_quote(&dir.display().to_string()));
    }
    // PowerShell 5.1 需要 BOM 才会按 UTF-8 读取脚本（用户名可能含中文）
    std::fs::write(&script_path, format!("\u{feff}{script}"))
        .map_err(|e| format!("写入安装脚本失败: {e}"))?;

    let outer = format!(
        "try {{ $p = Start-Process -FilePath 'powershell.exe' -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File','{script}') -Verb RunAs -Wait -PassThru -WindowStyle Hidden; exit $p.ExitCode }} catch {{ exit 1 }}",
        script = ps_quote(&script_path.display().to_string())
    );

    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &outer,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("启动管理员安装进程失败: {e}"))?;

    let code = out.status.code().unwrap_or(-1);
    let log = std::fs::read_to_string(&log_path).unwrap_or_default();
    let _ = std::fs::remove_file(&script_path);

    if code != 0 {
        let log_exists = log_path.is_file();
        let tail: Vec<&str> = log.lines().rev().take(12).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        let tail_text = if tail.is_empty() {
            "（无输出）".to_string()
        } else {
            tail.join(" | ")
        };
        let log_note = if log_exists {
            format!("安装日志已保留：{}", log_path.display())
        } else {
            "安装脚本没有产生日志".to_string()
        };
        let hint = if !log_exists {
            " 可能取消了管理员授权（UAC），请重试并在弹窗中点「是」。"
        } else if plan.vb.is_some() {
            " 若此前安装/卸载过 VB-Cable，或重试后仍失败，请先重启 Windows，再重新打开应用或点「重试」/「安装」（旧驱动服务需重启后才会彻底释放）。"
        } else {
            " 请重启 Windows 后重试；弹出用户账户控制时请点「是」。"
        };
        return Err(format!(
            "内置环境安装未完成（退出码 {code}）。{log_note}；脚本末尾输出：{tail_text}。{hint}"
        ));
    }
    let _ = std::fs::remove_file(&log_path);

    let mut names = Vec::new();
    if plan.obs.is_some() {
        names.push("OBS Studio");
    }
    if plan.vb.is_some() {
        names.push("VB-Cable");
    }
    Ok(format!("内置运行环境已完成静默安装：{}", names.join(" + ")))
}

#[cfg(not(windows))]
fn run_install_plan(_plan: &()) -> Result<String, String> {
    Err("仅 Windows 支持安装运行环境".into())
}

/// 获取扬声器链路状态（需求 A / B）。
#[tauri::command]
pub async fn get_speaker_status() -> Result<serde_json::Value, String> {
    #[cfg(windows)]
    {
        let has_loopback = tokio::task::spawn_blocking(|| {
            linkcast_audio::wasapi::LoopbackCapture::open_default().is_ok()
        })
        .await
        .unwrap_or(false);

        Ok(serde_json::json!({
            "available": has_loopback,
            "description": if has_loopback {
                "电脑声音可以传输到手机"
            } else {
                "未检测到可用的音频输出设备"
            }
        }))
    }
    #[cfg(not(windows))]
    {
        Ok(serde_json::json!({ "available": false, "description": "仅 Windows 支持" }))
    }
}

/// 读取用户输出偏好。
#[tauri::command]
pub async fn get_prefs(state: shared_state!()) -> Result<serde_json::Value, String> {
    let p = state.prefs.read().await.clone();
    serde_json::to_value(p).map_err(|e| e.to_string())
}

/// 修改用户输出偏好。
///
/// 注意：**开关只在下次连接时生效**。媒体管线的输出端在建链时固定下来，
/// 中途改动需要断开重连，这是为了避免运行时重建 WASAPI 设备带来的卡顿。
#[tauri::command]
pub async fn set_prefs(
    app: AppHandle,
    state: shared_state!(),
    prefs: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let mut cur = state.prefs.write().await;

    if let Some(v) = prefs.get("output_to_obs").and_then(|v| v.as_bool()) {
        cur.output_to_obs = v;
    }
    if let Some(v) = prefs.get("output_to_virtual_mic").and_then(|v| v.as_bool()) {
        cur.output_to_virtual_mic = v;
    }
    if let Some(v) = prefs.get("local_play").and_then(|v| v.as_bool()) {
        cur.local_play = v;
    }
    if let Some(v) = prefs.get("send_system_audio").and_then(|v| v.as_bool()) {
        cur.send_system_audio = v;
    }
    if let Some(v) = prefs.get("echo_guard").and_then(|v| v.as_bool()) {
        cur.echo_guard = v;
    }

    let out = cur.clone();
    drop(cur);

    let _ = app.emit(
        "linkcast://log",
        AppEvent::Log {
            level: "info".into(),
            message: "输出设置已保存，下次连接生效".into(),
        },
    );

    serde_json::to_value(out).map_err(|e| e.to_string())
}

/// 试听：本地播放 1 秒测试音，确认扬声器/耳机通路正常。
#[tauri::command]
pub async fn test_local_play() -> Result<String, String> {
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(|| -> Result<String, String> {
            use linkcast_audio::SpeakerPlayer;
            let mut p = SpeakerPlayer::open_default().map_err(|e| e.to_string())?;
            let fmt = p.format();

            // 800Hz 短提示音，比 440Hz 更容易在笔记本小喇叭上听到
            let mut pcm: Vec<u8> = Vec::with_capacity(48_000 * 2 / 2);
            for i in 0..24_000 {
                let t = i as f64 / 48_000.0;
                let env = (1.0 - t / 0.5).max(0.0);
                let v = (t * 800.0 * 2.0 * std::f64::consts::PI).sin() * 0.25 * env;
                pcm.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
            }

            let start = std::time::Instant::now();
            let mut off = 0;
            while off < pcm.len() && start.elapsed().as_secs() < 5 {
                match p.write(&pcm[off..]) {
                    Ok(0) | Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                    Ok(n) => off += n,
                }
            }
            p.stop();
            Ok(format!(
                "已向默认播放设备输出测试音（{}Hz {}ch）",
                fmt.sample_rate, fmt.channels
            ))
        })
        .await
        .map_err(|e| e.to_string())?
    }
    #[cfg(not(windows))]
    {
        Err("仅 Windows 支持".into())
    }
}

/// 读取应用设置（关闭窗口行为 / 开机自启动）。
#[tauri::command]
pub async fn get_app_settings(state: shared_state!()) -> Result<serde_json::Value, String> {
    let stored = state
        .settings
        .lock()
        .map_err(|_| "设置状态已损坏".to_string())?
        .clone();

    // 开机自启动以注册表实际状态为准：用户可能在「任务管理器 → 启动」里
    // 手动禁用过，界面不该继续显示为已开启。
    Ok(serde_json::json!({
        "close_action": stored.close_action,
        "autostart": crate::settings::autostart_registered(),
        "tray_hint_shown": stored.tray_hint_shown,
    }))
}

/// 保存应用设置。
#[tauri::command]
pub async fn set_app_settings(
    app: AppHandle,
    state: shared_state!(),
    settings: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let mut next = state
        .settings
        .lock()
        .map_err(|_| "设置状态已损坏".to_string())?
        .clone();

    if let Some(v) = settings.get("close_action").and_then(|v| v.as_str()) {
        next.close_action = match v {
            "tray" => CloseAction::Tray,
            "quit" => CloseAction::Quit,
            "ask" => CloseAction::Ask,
            other => return Err(format!("未知的关闭行为: {other}")),
        };
    }

    let mut autostart_to_apply = None;
    if let Some(v) = settings.get("autostart").and_then(|v| v.as_bool()) {
        if v != crate::settings::autostart_registered() {
            autostart_to_apply = Some(v);
        }
        next.autostart = v;
    }

    // 先改注册表，成功后再落盘：
    // 否则注册表写失败时，settings.json 已经记成 true，下次启动会自欺欺人。
    if let Some(v) = autostart_to_apply {
        crate::settings::set_autostart(v)?;
    }

    next.autostart = crate::settings::autostart_registered();
    next.save()?;

    *state
        .settings
        .lock()
        .map_err(|_| "设置状态已损坏".to_string())? = next.clone();

    let _ = app.emit(
        "linkcast://log",
        AppEvent::Log {
            level: "info".into(),
            message: "应用设置已保存".into(),
        },
    );

    Ok(serde_json::json!({
        "close_action": next.close_action,
        "autostart": crate::settings::autostart_registered(),
        "tray_hint_shown": next.tray_hint_shown,
    }))
}

/// 「每次询问」模式下，用户在弹窗里做出选择后调用。
#[tauri::command]
pub async fn resolve_close(
    app: AppHandle,
    state: shared_state!(),
    choice: String,
    remember: bool,
) -> Result<(), String> {
    let action = match choice.as_str() {
        "tray" => CloseAction::Tray,
        "quit" => CloseAction::Quit,
        other => return Err(format!("未知的关闭选择: {other}")),
    };

    if remember {
        let mut next = state
            .settings
            .lock()
            .map_err(|_| "设置状态已损坏".to_string())?
            .clone();
        next.close_action = action;
        next.save()?;
        *state
            .settings
            .lock()
            .map_err(|_| "设置状态已损坏".to_string())? = next;
    }

    match action {
        CloseAction::Quit => {
            log::info!("用户选择退出应用");
            app.exit(0);
        }
        CloseAction::Tray => {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.hide();
            }
            log::info!("用户选择最小化到托盘");
            let _ = app.emit(
                "linkcast://log",
                AppEvent::Log {
                    level: "info".into(),
                    message: "已最小化到托盘：程序仍在后台运行，点托盘图标可恢复。".into(),
                },
            );
        }
        CloseAction::Ask => {}
    }

    Ok(())
}

/// 注册所有命令。
pub fn handlers() -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        get_device_info,
        get_local_ip,
        get_pairing_qr,
        refresh_pairing_code,
        check_environment,
        open_download,
        list_phones,
        get_session,
        connect_phone,
        disconnect,
        bootstrap,
        get_stats,
        report_probe,
        get_onboarding,
        install_environment,
        auto_install_bundled_environment,
        open_guidance,
        get_bundled_environment,
        get_speaker_status,
        get_prefs,
        set_prefs,
        get_app_settings,
        set_app_settings,
        resolve_close,
        test_local_play,
    ]
}

/// 供 main 使用的状态注入辅助。
pub fn state_of(app: &AppHandle) -> Arc<AppState> {
    app.state::<Arc<AppState>>().inner().clone()
}
