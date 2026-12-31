//! 音频设备全量诊断：查默认设备、所有端点、格式
//!
//! 用途：排查「戴耳机却听不到声音」这类系统级配置问题。
//!
//! 用法：
//!   cargo run -p linkcast-desktop --example audio_diag

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    println!("╔══════════════════════════════════════════════════════╗");
    println!("║   Windows 音频设备诊断                               ║");
    println!("╚══════════════════════════════════════════════════════╝");
    println!();

    #[cfg(windows)]
    {
        use linkcast_audio::enumerate_devices;

        let inv = enumerate_devices()?;

        println!("=== 播放设备（我们往里写）===");
        for d in &inv.speakers {
            let mark = if d.is_default { " ★默认" } else { "" };
            println!("  {:<52}{}", d.name, mark);
        }
        println!();

        println!("=== 录音设备（我们从里读）===");
        for d in &inv.microphones {
            let mark = if d.is_default { " ★默认" } else { "" };
            println!("  {:<52}{}", d.name, mark);
        }
        println!();

        println!("=== LinkCast 识别结果 ===");
        match &inv.virtual_output {
            Some(d) => println!("  虚拟输出(CABLE Input) : {}", d.name),
            None => println!("  虚拟输出(CABLE Input) : ✗ 未找到"),
        }
        match &inv.virtual_input {
            Some(d) => println!("  虚拟输入(CABLE Output): {}", d.name),
            None => println!("  虚拟输入(CABLE Output): ✗ 未找到"),
        }
        println!();

        // ---- 关键判断 ----
        println!("=== 问题诊断 ===");

        let default_speaker = inv.speakers.iter().find(|d| d.is_default);
        if let Some(d) = default_speaker {
            let is_cable = d.name.to_lowercase().contains("cable");
            if is_cable {
                println!("  ✗✗✗ 严重问题：默认播放设备是 CABLE！");
                println!("      设备名：{}", d.name);
                println!("      这会导致：");
                println!("        1. 你所有音乐/视频都进了虚拟声卡，耳机听不到");
                println!("        2. 系统声音回环采集也出错");
                println!();
                println!("      → 请在 Windows「声音设置」里把默认输出改回你的耳机/扬声器");
            } else {
                println!("  ✓ 默认播放设备正常：{}", d.name);
                println!("      （如果你听不到网页声音，检查耳机的插孔/蓝牙连接）");
            }
        } else {
            println!("  ⚠ 查不到默认播放设备");
        }

        println!();
        let default_mic = inv.microphones.iter().find(|d| d.is_default);
        if let Some(d) = default_mic {
            println!("  默认录音设备：{}", d.name);
        }
    }

    Ok(())
}
