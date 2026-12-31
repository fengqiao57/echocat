// Windows 下隐藏控制台窗口（release 构建）
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Arc;

use linkcast_desktop_lib::{
    commands,
    settings::{self, AppSettings, CloseAction},
    single_instance,
    state::AppState,
    server, session,
};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    // 单实例：已有一个 LinkCast 在跑（可能收在托盘里）时，
    // 这次启动只负责把它的窗口唤到前台，然后立刻退出。
    if !single_instance::acquire() {
        log::info!("传声猫 已在运行，已请求显示已有窗口");
        return;
    }

    let device = session::desktop_device();
    let pairing_code = linkcast_core::protocol::generate_pairing_code();

    log::info!("{} v{} 启动中", linkcast_core::APP_NAME, env!("CARGO_PKG_VERSION"));
    log::info!("本机：{} ({})", device.name, device.id);
    // 打印配对码便于真机联调时从日志里直接读到，不用截图
    log::info!("配对码：{pairing_code}");

    let app_state = AppState::new(device, pairing_code);

    let state_for_setup = app_state.clone();
    let state_for_server = app_state.clone();
    let state_for_discovery = app_state.clone();
    // setup 闭包需要独立的 clone（manage 会 move 掉 state_for_setup）
    let state_for_attach = app_state.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(state_for_setup)
        .setup(move |app| {
            let handle = app.handle().clone();

            // 注入 AppHandle，让 state.emit() 能把事件推给前端。
            //
            // # 为什么必须放在最前面
            //
            // 后面的 spawn_signaling_server / spawn_discovery 会很快
            // 触发 PhonesUpdated 等事件；如果 AppHandle 还没注入，
            // 这些事件只会进内部 broadcast，前端永远收不到。
            //
            // 这正是「后端日志显示已登记手机、界面却始终空白」的原因。
            {
                let st = state_for_attach;
                let h = handle.clone();
                tauri::async_runtime::block_on(async move {
                    st.attach_app(h).await;
                });
            }
            log::info!("AppHandle 已注入，事件可推送至前端");

            // 明确取消「始终置顶」：本应用不是悬浮窗，
            // 不能挡住浏览器 / 会议软件。以前自动化截图脚本用
            // SetWindowPos(HWND_TOPMOST) 置顶后没恢复，会留下这个错觉。
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.set_always_on_top(false);
            }

            // 托盘图标：关闭窗口后仍能恢复 / 退出
            if let Err(e) = build_tray(&handle) {
                log::warn!("托盘图标创建失败: {e}");
            }

            // 第二个实例启动时通过命名事件通知这里显示窗口
            single_instance::listen_show(handle.clone());

            // 若用户开过开机自启动，换目录 / 升级后自动修正注册表里的路径
            let settings_now = AppSettings::load();
            if settings_now.autostart {
                if let Err(e) = settings::set_autostart(true) {
                    log::warn!("刷新开机自启动失败: {e}");
                }
            }

            // 启动信令服务（接受手机连入）
            server::spawn_signaling_server(handle.clone(), state_for_server)
                .map_err(|e| e.to_string())?;

            // 启动局域网发现
            server::spawn_discovery(handle, state_for_discovery)
                .map_err(|e| e.to_string())?;

            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let state = app.state::<Arc<AppState>>().inner().clone();
                let action = state
                    .settings
                    .lock()
                    .map(|s| s.close_action)
                    .unwrap_or_default();

                match action {
                    // 直接退出：放行默认关闭流程
                    CloseAction::Quit => {}

                    // 默认：收起到托盘。连接、采集、下行都保持运行。
                    CloseAction::Tray => {
                        api.prevent_close();
                        let _ = window.hide();
                        log::info!("窗口已最小化到托盘（连接保持）");

                        let first_time = {
                            let mut show_hint = false;
                            if let Ok(mut s) = state.settings.lock() {
                                if !s.tray_hint_shown {
                                    s.tray_hint_shown = true;
                                    let _ = s.save();
                                    show_hint = true;
                                }
                            }
                            show_hint
                        };
                        if first_time {
                            let _ = app.emit(
                                "linkcast://log",
                                linkcast_desktop_lib::AppEvent::Log {
                                    level: "info".into(),
                                    message: "已最小化到托盘：程序仍在后台运行，点右下角托盘图标可恢复，右键可退出。可在「应用设置」里改成直接退出。".into(),
                                },
                            );
                        }
                    }

                    // 每次询问：交给前端弹窗，用户选择后再执行
                    CloseAction::Ask => {
                        api.prevent_close();
                        let _ = window.show();
                        let _ = window.unminimize();
                        let _ = window.set_focus();
                        let _ = window.emit("linkcast://close-requested", ());
                    }
                }
            }
        })
        .invoke_handler(commands::handlers())
        .run(tauri::generate_context!())
        .expect("传声猫 启动失败");
}

/// 创建托盘图标与右键菜单。
fn build_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    let show_item = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "退出传声猫", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show_item, &quit_item])?;

    let mut builder = TrayIconBuilder::with_id("main-tray")
        .tooltip("传声猫 — 手机当摄像头/麦克风/扬声器")
        .menu(&menu)
        // 左键直接显示窗口，右键才弹菜单（更符合 Windows 习惯）
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => single_instance::show_main(app),
            "quit" => {
                log::info!("托盘菜单：退出应用");
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                single_instance::show_main(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    builder.build(app)?;
    log::info!("托盘图标已创建");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {}
}
