//! 真机联调工具
//!
//! 用途：在真机上运行时，从命令行快速确认「电脑端各环节是否就绪」。
//!
//! 检查项：
//! 1. 本机 IP 与信令端口
//! 2. OBS 虚拟摄像头是否可用
//! 3. VB-Cable 虚拟声卡是否可用
//! 4. 媒体端口是否可绑定
//! 5. 系统声音回环是否可采集
//!
//! 用法：
//!   cargo run -p linkcast-desktop --example diagnose

use std::net::UdpSocket;
use std::time::Duration;

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    println!("╔══════════════════════════════════════════════════════════╗");
    println!("║        LinkCast 真机联调自检                             ║");
    println!("╚══════════════════════════════════════════════════════════╝");
    println!();

    let mut ok = 0;
    let mut fail = 0;

    // ---- 1. 本机网络 ----
    println!("[1] 网络");
    match linkcast_desktop_lib::net::local_ipv4() {
        Some(ip) => {
            println!("    本机 IP      : {ip}  ✓");
            println!("    信令端口     : {} (TCP)", linkcast_core::SIGNALING_PORT);
            println!("    媒体端口     : {} (UDP)", linkcast_desktop_lib::pipeline::MEDIA_PORT_IN);
            println!();
            println!("    >>> 手机上的配对码连接目标：{ip}:{}", linkcast_core::SIGNALING_PORT);
            ok += 1;
        }
        None => {
            println!("    本机 IP      : 获取失败 ✗");
            fail += 1;
        }
    }

    // ---- 2. 端口可用性 ----
    println!();
    println!("[2] 端口");
    for (name, port) in [
        ("信令", linkcast_core::SIGNALING_PORT),
        ("媒体入", linkcast_desktop_lib::pipeline::MEDIA_PORT_IN),
        ("媒体出", linkcast_desktop_lib::pipeline::MEDIA_PORT_OUT),
    ] {
        let tcp = std::net::TcpListener::bind(("0.0.0.0", port));
        if tcp.is_ok() {
            println!("    {name} {port}    : 可用 ✓");
            ok += 1;
        } else {
            println!("    {name} {port}    : 被占用 ✗");
            fail += 1;
        }
    }
    let udp = UdpSocket::bind(("0.0.0.0", linkcast_port::DISCOVERY));
    match udp {
        Ok(_) => {
            println!("    发现 47119   : 可用 ✓");
            ok += 1;
        }
        Err(_) => {
            println!("    发现 47119   : 被占用 ✗");
            fail += 1;
        }
    }

    // ---- 3. OBS 虚拟摄像头 ----
    println!();
    println!("[3] 视频输出（OBS 虚拟摄像头）");
    #[cfg(windows)]
    {
        let installed = linkcast_video::obs_camera_installed();
        if installed {
            println!("    驱动注册     : 已注册 ✓");
            match linkcast_video::ObsVirtualCam::open(640, 480, 30) {
                Ok(mut cam) => {
                    println!("    共享内存     : 创建成功 ✓");
                    println!("    队列状态     : {:?}", cam.state());
                    let frame = linkcast_video::Nv12Frame::new(640, 480);
                    if cam.write_frame(&frame) {
                        println!("    写入测试帧   : 成功 ✓");
                        ok += 1;
                    } else {
                        println!("    写入测试帧   : 失败 ✗");
                        fail += 1;
                    }
                    cam.stop();
                }
                Err(e) => {
                    println!("    共享内存     : 创建失败 ✗ ({e})");
                    fail += 1;
                }
            }
        } else {
            println!("    驱动注册     : 未注册 ✗");
            println!("    >>> 请运行 OBS 的 virtualcam-install.bat 或以管理员权限注册 DLL");
            fail += 1;
        }
    }

    // ---- 4. 音频设备 ----
    println!();
    println!("[4] 音频设备（VB-Cable）");
    #[cfg(windows)]
    {
        match linkcast_audio::enumerate_devices() {
            Ok(inv) => {
                println!("    麦克风       : {} 个", inv.microphones.len());
                println!("    扬声器       : {} 个", inv.speakers.len());

                match &inv.virtual_output {
                    Some(d) => {
                        println!("    虚拟输出     : {}  ✓", d.name);
                        ok += 1;
                    }
                    None => {
                        println!("    虚拟输出     : 未找到 ✗");
                        fail += 1;
                    }
                }
                match &inv.virtual_input {
                    Some(d) => {
                        println!("    虚拟输入     : {}  ✓", d.name);
                        ok += 1;
                    }
                    None => {
                        println!("    虚拟输入     : 未找到 ✗");
                        fail += 1;
                    }
                }
                println!();
                println!("    >>> {}", inv.guidance());
            }
            Err(e) => {
                println!("    枚举失败     : {e} ✗");
                fail += 1;
            }
        }
    }

    // ---- 5. 系统声音回环 ----
    println!();
    println!("[5] 系统声音采集（电脑声音 → 手机）");
    #[cfg(windows)]
    {
        use linkcast_audio::wasapi::LoopbackCapture;
        match LoopbackCapture::open_default() {
            Ok(mut cap) => {
                let fmt = cap.format();
                println!(
                    "    回环采集     : {}Hz {}ch {}bit ✓",
                    fmt.sample_rate, fmt.channels, fmt.bits_per_sample
                );

                // 尝试读一小段，确认真的有数据流
                let deadline = std::time::Instant::now() + Duration::from_millis(600);
                let mut total = 0usize;
                while std::time::Instant::now() < deadline {
                    match cap.read() {
                        Ok(Some(d)) => total += d.len(),
                        Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                        Err(_) => break,
                    }
                }
                cap.stop();
                if total > 0 {
                    println!("    实测读数     : {total} 字节 ✓");
                    ok += 1;
                } else {
                    println!("    实测读数     : 0 字节（可能当前无声音）");
                }
            }
            Err(e) => {
                println!("    回环采集     : 打开失败 ✗ ({e})");
                fail += 1;
            }
        }
    }

    // ---- 汇总 ----
    println!();
    println!("╔══════════════════════════════════════════════════════════╗");
    println!("║  结果                                                    ║");
    println!("╠══════════════════════════════════════════════════════════╣");
    println!("║  通过: {ok:<3}   失败: {fail:<3}                                   ║");
    println!("╚══════════════════════════════════════════════════════════╝");

    if fail == 0 {
        println!();
        println!("✓ 电脑端已完全就绪，可以在手机上连接了");
    } else {
        println!();
        println!("✗ 有 {fail} 项未就绪，请按上面的提示修复");
    }

    Ok(())
}

/// 端口常量（避免依赖内部模块可见性）
mod linkcast_port {
    pub const DISCOVERY: u16 = 47119;
}
