//! 环境检测
//!
//! 本项目复用已签名的虚拟设备，用户需要装：
//! 1. **OBS Studio** —— 提供 `OBS Virtual Camera`
//! 2. **VB-Cable** —— 提供 `CABLE Input` / `CABLE Output` 虚拟声卡
//!
//! 检测不到时，UI 要引导用户去装，否则用户会卡在这一步。
//! 这是「不花钱」方案的关键一环。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 环境检测结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Environment {
    /// OBS 虚拟摄像头是否可用
    pub obs_camera: bool,
    /// 虚拟声卡输入设备（电脑把声音写给手机听）
    pub virtual_audio_in: bool,
    /// 虚拟声卡输出设备（手机麦克风给电脑用）
    pub virtual_audio_out: bool,
    /// OBS 安装路径（若找到）
    pub obs_path: Option<String>,
    /// 检查中遇到的问题
    pub problems: Vec<String>,
}

impl Environment {
    /// 是否完全就绪。
    pub fn is_ready(&self) -> bool {
        self.obs_camera && self.virtual_audio_in && self.virtual_audio_out
    }
}

/// 短时缓存：发现手机每 2 秒广播一次，前端会跟着刷新引导；
/// 每次都跑环境检测会反复启动 PowerShell（会闪窗、浪费 CPU）。
static CHECK_CACHE: Mutex<Option<(Instant, Environment)>> = Mutex::new(None);

/// 清理环境检测缓存（安装结束后必须调用，否则 3 秒内仍返回旧的「未安装」）。
pub fn invalidate_cache() {
    if let Ok(mut g) = CHECK_CACHE.lock() {
        *g = None;
    }
}

/// 供引导页使用：3 秒内复用上一次结果。
pub fn check_cached() -> Environment {
    if let Ok(mut g) = CHECK_CACHE.lock() {
        if let Some((at, env)) = g.as_ref() {
            if at.elapsed() < Duration::from_secs(3) {
                return env.clone();
            }
        }
        let env = check();
        *g = Some((Instant::now(), env.clone()));
        return env;
    }
    check()
}

/// 检查本机环境。
///
/// 用「文件存在 + 注册表/设备名」双重判断，避免误报。
pub fn check() -> Environment {    let mut problems = Vec::new();

    let obs_path = find_obs();
    let obs_camera = obs_path.is_some() || obs_driver_registered();
    if !obs_camera {
        problems.push("未检测到 OBS Studio，无法使用虚拟摄像头".into());
    }

    let (virtual_audio_in, virtual_audio_out) = find_vb_cable();
    if !virtual_audio_in || !virtual_audio_out {
        problems.push("未检测到 VB-Cable 虚拟声卡，无法使用虚拟麦克风/扬声器".into());
    }

    Environment {
        obs_camera,
        virtual_audio_in,
        virtual_audio_out,
        obs_path: obs_path.map(|p| p.display().to_string()),
        problems,
    }
}

/// 常见安装位置查找 OBS。
fn find_obs() -> Option<PathBuf> {    let candidates = [
        r"C:\Program Files\obs-studio\bin\64bit\obs64.exe",
        r"C:\Program Files (x86)\obs-studio\bin\32bit\obs32.exe",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.exists() {
            return Some(p);
        }
    }

    // 注册表里找（用户可能装到别的盘）
    #[cfg(windows)]
    {
        if let Some(path) = reg_query(r"HKLM\SOFTWARE\OBS Studio", "InstallPath") {
            let p = PathBuf::from(path);
            if p.exists() {
                return Some(p);
            }
        }
    }

    None
}

/// 供引导页「打开 OBS」使用：返回 obs64.exe 路径。
pub fn obs_executable() -> Option<PathBuf> {
    find_obs()
}

/// OBS 虚拟摄像头在 Windows 上注册为一个 DirectShow 滤镜。
/// 这里用驱动目录特征判断，作为 exe 检测的补充。
fn obs_driver_registered() -> bool {
    #[cfg(windows)]
    {
        // OBS 虚拟摄像头驱动安装在 Program Files 下
        let dir = PathBuf::from(r"C:\Program Files\obs-studio\data\obs-plugins\win-dshow");
        return dir.exists();
    }
    #[allow(unreachable_code)]
    false
}

/// 查找 VB-Cable 设备。
///
/// VB-Cable 安装后会在注册表中登记两个音频端点：
/// - `CABLE Input`：电脑播放给它（即「虚拟扬声器」，声音送给手机）
/// - `CABLE Output`：会议软件把它当麦克风选
fn find_vb_cable() -> (bool, bool) {
    #[cfg(windows)]
    {
        let names = list_audio_device_names();
        let input = names.iter().any(|n| n.contains("CABLE Input"));
        let output = names.iter().any(|n| n.contains("CABLE Output"));
        return (input, output);
    }
    #[allow(unreachable_code)]
    (false, false)
}

/// 列出本机音频设备名称。
///
/// 生产实现应走 WASAPI（`IMMDeviceEnumerator::EnumAudioEndpoints`）。
/// 这里用一个轻量方式：查注册表 MMDevices，避免在检测阶段引入
/// 重量级依赖。
#[cfg(windows)]
fn list_audio_device_names() -> Vec<String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    // 用 PowerShell 读注册表最快，且不引入额外 crate。
    let script = r#"
$ErrorActionPreference='SilentlyContinue'
Get-ChildItem 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio' -Recurse |
  Where-Object { $_.Name -like '*Properties' } |
  ForEach-Object {
    $p = Get-ItemProperty $_.PSPath
    $p.PSObject.Properties |
      Where-Object { $_.Name -eq '{b3f8fa53-0004-438e-9003-51a46e139bfc},6' -or $_.Name -eq '{a45c254e-df1c-4efd-8020-67d146a850e0},2' } |
      ForEach-Object { $_.Value }
  } | Select-Object -Unique
"#;

    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        // 后台检测不能闪窗：连接期间会多次检测环境
        .creation_flags(0x0800_0000)
        .output();

    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .lines()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(windows)]
fn reg_query(key: &str, value: &str) -> Option<String> {
    use std::process::Command;
    let out = Command::new("reg")
        .args(["query", key, "/v", value])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .find(|l| l.contains(value))
        .and_then(|l| l.split("REG_SZ").nth(1))
        .map(|s| s.trim().to_string())
}

/// 下载引导链接。
pub struct DownloadLinks;

impl DownloadLinks {
    pub const OBS: &'static str = "https://obsproject.com/download";
    pub const VB_CABLE: &'static str = "https://vb-audio.com/Cable/";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_ready_logic() {
        let env = Environment {
            obs_camera: true,
            virtual_audio_in: true,
            virtual_audio_out: true,
            obs_path: None,
            problems: vec![],
        };
        assert!(env.is_ready());
    }

    #[test]
    fn environment_not_ready() {
        let env = Environment {
            obs_camera: false,
            virtual_audio_in: false,
            virtual_audio_out: false,
            obs_path: None,
            problems: vec!["x".into()],
        };
        assert!(!env.is_ready());
    }
}
