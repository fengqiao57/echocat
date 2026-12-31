//! 单实例控制：同一时间只允许一个 LinkCast 进程
//!
//! # 行为
//!
//! - 第一次启动：创建命名互斥体 + 命名事件，正常启动
//! - 第二次启动：发现互斥体已存在 → `SetEvent` 通知第一个实例 → 自己立即退出
//! - 第一个实例收到通知：把主窗口从托盘/最小化状态恢复并置前
//!
//! # 为什么不用第三方插件
//!
//! 这里只需要「一个命名互斥体 + 一个命名事件」，Win32 两三个调用就够；
//! 用原生 FFI 可以避免多引入依赖，也符合本项目「完全离线、体积小」的取向。

use std::sync::OnceLock;

use tauri::{AppHandle, Manager};

/// 第一个实例创建、后续实例 `SetEvent` 的唤醒事件（以 usize 存句柄，便于跨线程）。
static SHOW_EVENT: OnceLock<usize> = OnceLock::new();
static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();

#[cfg(windows)]
mod win {
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use std::time::Duration;

    pub type Handle = *mut c_void;

    extern "system" {
        pub fn CreateMutexW(attrs: *mut c_void, initial_owner: i32, name: *const u16) -> Handle;
        pub fn CreateEventW(
            attrs: *mut c_void,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> Handle;
        pub fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> Handle;
        pub fn SetEvent(handle: Handle) -> i32;
        pub fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
        pub fn CloseHandle(handle: Handle) -> i32;
        pub fn GetLastError() -> u32;
    }

    const ERROR_ALREADY_EXISTS: u32 = 183;
    const EVENT_MODIFY_STATE: u32 = 0x0002;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const WAIT_OBJECT_0: u32 = 0;

    const MUTEX_NAME: &str = "Local\\LinkCast.SingleInstance.Mutex";
    const EVENT_NAME: &str = "Local\\LinkCast.SingleInstance.Show";

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    /// 尝试成为唯一实例。
    ///
    /// 返回 `true` 表示本进程是第一个实例；
    /// 返回 `false` 表示已有实例在运行（已通知它显示窗口，本进程应直接退出）。
    pub fn acquire() -> bool {
        unsafe {
            let name = wide(MUTEX_NAME);
            let mutex = CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr());
            // 必须在 CreateMutexW 之后立刻读，任何其它调用都可能覆盖 LastError
            let already = GetLastError() == ERROR_ALREADY_EXISTS;

            if mutex.is_null() {
                // 创建失败（极罕见）时不阻止启动，避免彻底打不开
                return true;
            }

            if already {
                CloseHandle(mutex);
                notify_existing();
                return false;
            }

            // mutex 句柄故意不关闭：进程退出时由系统回收
            let ev_name = wide(EVENT_NAME);
            let ev = CreateEventW(std::ptr::null_mut(), 0, 0, ev_name.as_ptr());
            if !ev.is_null() {
                let _ = super::SHOW_EVENT.set(ev as usize);
            }
            true
        }
    }

    fn notify_existing() {
        unsafe {
            let name = wide(EVENT_NAME);
            let mut ev = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
            // 第一个实例可能还在启动阶段，等它把事件创建好
            for _ in 0..20 {
                if !ev.is_null() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
                ev = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
            }
            if !ev.is_null() {
                let _ = SetEvent(ev);
                CloseHandle(ev);
            }
        }
    }

    /// 在后台等待「显示窗口」通知；在 Tauri setup 里调用一次。
    pub fn listen_show(app: tauri::AppHandle) {
        let Some(ev) = super::SHOW_EVENT.get().copied() else {
            return;
        };
        let _ = super::APP_HANDLE.set(app);

        std::thread::spawn(move || unsafe {
            let ev = ev as Handle;
            loop {
                if WaitForSingleObject(ev, INFINITE) == WAIT_OBJECT_0 {
                    if let Some(app) = super::APP_HANDLE.get() {
                        super::show_main(app);
                    }
                }
            }
        });
    }
}

#[cfg(not(windows))]
pub fn acquire() -> bool {
    true
}

#[cfg(not(windows))]
pub fn listen_show(_app: AppHandle) {}

#[cfg(windows)]
pub use win::{acquire, listen_show};

/// 显示并聚焦主窗口（托盘恢复 / 二次启动唤起共用）。
pub fn show_main(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
        let _ = win.set_always_on_top(false);
    }
    log::info!("已显示主窗口");
}
