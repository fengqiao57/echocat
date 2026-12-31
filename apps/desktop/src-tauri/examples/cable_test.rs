//! VB-Cable 写入诊断：验证格式转换是否正确
//!
//! 与之前的版本不同，这个版本用 **单声道 i16** 输入（与真实管线一致），
//! 由 VirtualMicWriter 内部转换成设备格式。
//!
//! 如果转换正确，用 Windows「录音机」或 OBS 监听 CABLE Output
//! 应该能听到清晰的 440Hz 音；如果听到噪声或没声音，说明转换有误。
//!
//! 用法：
//!   cargo run -p linkcast-desktop --example cable_test

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    println!("╔══════════════════════════════════════════════════════╗");
    println!("║   VB-Cable 格式转换诊断                              ║");
    println!("╚══════════════════════════════════════════════════════╝");
    println!();

    #[cfg(windows)]
    {
        use linkcast_audio::enumerate_devices;
        use linkcast_audio::wasapi::VirtualMicWriter;

        let inv = enumerate_devices()?;

        let Some(dev) = inv.virtual_output.clone() else {
            println!("✗ 找不到虚拟输出设备");
            return Ok(());
        };

        println!("写入设备: {}", dev.name);
        println!();

        let mut writer = match VirtualMicWriter::open(&dev.id) {
            Ok(w) => w,
            Err(e) => {
                println!("✗ 打开失败: {e}");
                return Ok(());
            }
        };

        let fmt = writer.format();
        println!("设备混音格式: {}Hz {}ch {}bit",
            fmt.sample_rate, fmt.channels, fmt.bits_per_sample);
        println!("  → 每帧 {} 字节", fmt.bytes_per_frame());
        println!();

        // 生成 3 秒 440Hz 单声道 i16（与 Opus 解码输出格式一致）
        let sample_rate = 48_000u32;
        let seconds = 3;
        let total = sample_rate as usize * seconds;
        let mut pcm: Vec<u8> = Vec::with_capacity(total * 2);

        for i in 0..total {
            let t = i as f64 / sample_rate as f64;
            // 明显的 440Hz 正弦，幅度 0.3
            let val = (t * 440.0 * 2.0 * std::f64::consts::PI).sin() * 0.3;
            let s = (val * 32767.0) as i16;
            pcm.extend_from_slice(&s.to_le_bytes());
        }

        println!("输入: 单声道 i16，共 {} 字节（{} 秒 440Hz）", pcm.len(), seconds);
        println!("开始写入...请用「录音机」或 OBS 监听 CABLE Output");
        println!();

        let mut written = 0usize;
        let start = std::time::Instant::now();

        while written < pcm.len() && start.elapsed().as_secs() < 10 {
            match writer.write(&pcm[written..]) {
                Ok(n) if n > 0 => written += n,
                Ok(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                Err(e) => {
                    println!("✗ 写入失败: {e}");
                    break;
                }
            }
        }

        writer.stop();

        println!();
        println!("完成: 写入 {} / {} 字节", written, pcm.len());
        if written == pcm.len() {
            println!("✓ 全部写入成功");
            println!();
            println!("如果你听到了清晰的「嘟——」声，说明音频链路正常。");
            println!("如果听到噪声，说明格式转换仍有问题。");
        } else {
            println!("⚠ 只写入了部分");
        }
    }

    Ok(())
}
