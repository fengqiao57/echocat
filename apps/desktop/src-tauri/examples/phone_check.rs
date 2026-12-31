//! 真机联调：手机端状态检查工具（通过 adb）
//!
//! 在 APK 安装后运行，快速确认：
//! 1. 应用是否安装成功
//! 2. 权限是否授予
//! 3. 原生库是否加载成功（看 logcat）
//! 4. 能否连到电脑的信号端口
//!
//! 用法：
//!   cargo run -p linkcast-desktop --example phone_check

use std::process::Command;

fn adb(args: &[&str]) -> String {
    let out = Command::new("adb")
        .args(args)
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).to_string()
            + &String::from_utf8_lossy(&o.stderr),
        Err(e) => format!("adb 执行失败: {e}"),
    }
}

fn main() {
    println!("╔══════════════════════════════════════════════════════════╗");
    println!("║        LinkCast 手机端联调检查                           ║");
    println!("╚══════════════════════════════════════════════════════════╝");
    println!();

    let pkg = "app.linkcast.mobile";

    // 1. 设备
    let devices = adb(&["devices"]);
    let connected = devices.lines().any(|l| l.contains("device") && !l.contains("List of devices"));
    if !connected {
        println!("✗ 没有已连接的设备");
        println!("{}", devices);
        return;
    }
    println!("[1] 设备连接      : ✓");

    // 2. 是否安装
    let pm = adb(&["shell", "pm", "list", "packages", pkg]);
    if pm.contains(pkg) {
        let ver = adb(&["shell", "dumpsys", "package", pkg])
            .lines()
            .find(|l| l.contains("versionName"))
            .map(|l| l.trim().to_string())
            .unwrap_or_default();
        println!("[2] 应用安装      : ✓ ({ver})");
    } else {
        println!("[2] 应用安装      : ✗ 未安装");
        println!();
        println!("请先安装 APK：");
        println!("  adb install -r <apk 路径>");
        return;
    }

    // 3. 权限
    let perms = adb(&["shell", "dumpsys", "package", pkg]);
    let granted: Vec<&str> = perms
        .lines()
        .filter(|l| l.contains("android.permission.") && l.contains("granted=true"))
        .filter_map(|l| {
            l.split("android.permission.")
                .nth(1)
                .and_then(|s| s.split(':').next())
        })
        .collect();

    println!("[3] 已授予权限    : {} 项", granted.len());
    for p in &granted {
        if matches!(*p, "CAMERA" | "RECORD_AUDIO" | "INTERNET") {
            println!("      ✓ {p}");
        }
    }
    let has_camera = granted.contains(&"CAMERA");
    let has_mic = granted.contains(&"RECORD_AUDIO");
    if !has_camera || !has_mic {
        println!("      ! 相机或麦克风权限未授予，首次启动时需在手机上点允许");
    }

    // 4. 原生库
    let abi = adb(&["shell", "getprop", "ro.product.cpu.abi"]);
    println!("[4] 设备架构      : {}", abi.trim());

    let apk_path = adb(&["shell", "pm", "path", pkg]);
    let apk_file = apk_path
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .trim_start_matches("package:")
        .to_string();

    if !apk_file.is_empty() {
        let libs = adb(&["shell", "unzip", "-l", &apk_file]);
        let has_lib = libs.contains("liblinkcast_mobile_app_lib.so");
        println!(
            "[5] 原生库打包    : {}",
            if has_lib { "✓ 已包含" } else { "✗ 缺失" }
        );
    }

    // 5. 网络连通（手机 ping 电脑）
    println!();
    println!("[6] 网络连通性");
    let route = adb(&["shell", "ip", "-f", "inet", "addr", "show", "wlan0"]);
    if let Some(line) = route.lines().find(|l| l.contains("inet ")) {
        let phone_ip = line
            .split_whitespace()
            .nth(1)
            .unwrap_or("?")
            .split('/')
            .next()
            .unwrap_or("?");
        println!("      手机 IP       : {phone_ip}");
    }

    // 尝试 ping 电脑
    let my_ip = linkcast_desktop_lib::net::local_ipv4()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "192.168.1.105".into());
    let ping = adb(&["shell", "ping", "-c", "2", "-W", "2", &my_ip]);
    let reachable = ping.contains("2 received") || ping.contains("1 received");
    println!(
        "      ping 电脑 {my_ip} : {}",
        if reachable { "✓ 可达" } else { "✗ 不通" }
    );
    if !reachable {
        println!("      >>> 请确认手机与电脑在同一 Wi-Fi（手机需连 5GHz 或不隔离的 2.4GHz）");
    }

    // 6. 最近日志
    println!();
    println!("[7] 应用最近日志（最后 15 行）");
    let logs = adb(&["logcat", "-d", "-t", "60", "-s", "LinkCast:V", "LinkCastNative:V", "Rust:V", "AndroidRuntime:E"]);
    for line in logs.lines().rev().take(15).collect::<Vec<_>>().into_iter().rev() {
        let t = line.trim();
        if !t.is_empty() {
            println!("      {t}");
        }
    }

    println!();
    println!("══════════════════════════════════════════════════════════");
    if has_camera && has_mic && reachable {
        println!("✓ 手机端已就绪，可以在应用里输入配对码连接了");
    } else {
        println!("! 还有未就绪的项，请按上面提示处理");
    }
}
