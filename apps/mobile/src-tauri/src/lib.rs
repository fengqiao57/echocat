//! LinkCast Android 应用库入口
//!
//! # 为什么需要 lib.rs
//!
//! Tauri 2 的 Android 构建通过 `cargo build --lib` 生成
//! `liblinkcast_mobile_app.so`，再由 Gradle 打包进 APK。
//! 因此必须有 `[lib]` 目标（cdylib），不能只有 main.rs。
//!
//! 桌面端是「可执行文件」，移动端是「动态库 + 系统 Activity 宿主」，
//! 这是两者最根本的差异。

use linkcast_mobile::commands::tauri_commands;

/// 移动端入口。由 Tauri 生成的 Kotlin `MainActivity` 调用。
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 日志初始化失败不影响主流程。
    // Android 上 stderr 不可见，改写到 logcat（tag `LinkCast`）；
    // 其他平台仍用 env_logger 输出到控制台。
    #[cfg(target_os = "android")]
    {
        linkcast_mobile::android_log::init();
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = env_logger::Builder::from_env(
            env_logger::Env::default().default_filter_or("info"),
        )
        .try_init();
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            tauri_commands::get_phone_info,
            tauri_commands::get_mobile_stats,
            tauri_commands::get_mobile_session,
            tauri_commands::connect_desktop,
            tauri_commands::disconnect_desktop,
            tauri_commands::set_features,
            tauri_commands::get_camera_state,
            tauri_commands::switch_camera,
            tauri_commands::set_speaker_mode,
            tauri_commands::get_speaker_mode,
            tauri_commands::get_strong_echo_guard,
            tauri_commands::set_strong_echo_guard,
            tauri_commands::get_battery_opt_status,
            tauri_commands::open_app_settings,
            tauri_commands::open_external,
            tauri_commands::scan_qr_code,
        ])
        .run(tauri::generate_context!())
        .expect("LinkCast mobile 启动失败");
}
