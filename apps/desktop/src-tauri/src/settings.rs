//! 应用级设置：关闭窗口行为、开机自启动
//!
//! 存在 `%APPDATA%\LinkCast\settings.json`，与输出偏好（`UserPrefs`）分开：
//! 那些是「本次连接输出到哪」，这些是「应用本身怎么活」。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 点窗口右上角 × 时的行为。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CloseAction {
    /// 最小化到托盘（默认）：连接保持，托盘图标可恢复
    #[default]
    Tray,
    /// 直接退出应用
    Quit,
    /// 每次弹窗询问
    Ask,
}

/// 应用设置。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub close_action: CloseAction,
    /// 开机自启动（写 HKCU 的 Run 项）
    pub autostart: bool,
    /// 「已最小化到托盘」的提示是否只提示过一次
    pub tray_hint_shown: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            close_action: CloseAction::Tray,
            autostart: false,
            tray_hint_shown: false,
        }
    }
}

impl AppSettings {
    /// 设置文件路径。
    ///
    /// Windows 用 `%APPDATA%\LinkCast\settings.json`；
    /// 其他平台仅用于开发调试，放到用户目录下。
    pub fn path() -> PathBuf {
        #[cfg(windows)]
        {
            if let Ok(appdata) = std::env::var("APPDATA") {
                return PathBuf::from(appdata).join("LinkCast").join("settings.json");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join(".config")
                .join("LinkCast")
                .join("settings.json");
        }
        std::env::current_dir()
            .unwrap_or_default()
            .join("linkcast-settings.json")
    }

    /// 读设置；文件不存在或损坏时返回默认值（不阻塞启动）。
    pub fn load() -> Self {
        match std::fs::read_to_string(Self::path()) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                log::warn!("设置文件解析失败，使用默认设置: {e}");
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    /// 写设置。
    pub fn save(&self) -> Result<(), String> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("创建设置目录失败: {e}"))?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&path, json).map_err(|e| format!("写设置失败: {e}"))
    }
}

// ---- 开机自启动（Windows：HKCU\...\Run） ----

#[cfg(windows)]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const RUN_VALUE: &str = "LinkCast";

/// 是否已登记开机自启动。
#[cfg(windows)]
pub fn autostart_registered() -> bool {
    use std::process::Command;
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    Command::new("reg")
        .args(["query", RUN_KEY, "/v", RUN_VALUE])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// 写入 / 删除开机自启动项。
///
/// 用 `reg.exe` 而不是引入 winreg / windows crate：
/// 只在用户点开关时调用一次，够用且不增加依赖。
#[cfg(windows)]
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let exe = std::env::current_exe().map_err(|e| format!("取程序路径失败: {e}"))?;
    let quoted = format!("\"{}\"", exe.display());

    let status = if enabled {
        Command::new("reg")
            .args([
                "add", RUN_KEY, "/v", RUN_VALUE, "/t", "REG_SZ", "/d", &quoted, "/f",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
    } else {
        Command::new("reg")
            .args(["delete", RUN_KEY, "/v", RUN_VALUE, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
    }
    .map_err(|e| format!("调用 reg.exe 失败: {e}"))?;

    if enabled && !status.success() {
        return Err("写入开机自启动失败（注册表被拒绝访问）".into());
    }
    // 关闭时若本来就没有该项，reg delete 会返回非 0，这里视为成功。
    Ok(())
}

#[cfg(not(windows))]
pub fn autostart_registered() -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_autostart(_enabled: bool) -> Result<(), String> {
    Err("仅 Windows 支持开机自启动".into())
}
