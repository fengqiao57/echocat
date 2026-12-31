// LinkCast Android 可执行入口（仅桌面调试用）
//
// 真正的 Android 入口在 lib.rs 的 `run()`，
// 由 Tauri 生成的 Kotlin MainActivity 通过 JNI 调用。
//
// 这个 main 只用于在 Windows/Linux 上做 UI 调试（不打包进 APK）。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    linkcast_mobile_app_lib::run();
}
