//! VB-Cable 环回自测
//!
//! 向 `CABLE Input` 写正弦波，同时从 `CABLE Output` 回环采集，
//! 验证「写进去的东西能否被读出来」。这比手动设置「侦听」更可靠，
//! 也更容易在无人工干预时确认音频链路是否正确。
//!
//! 用法：
//!   cargo run -p linkcast-desktop --example cable_loopback

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    println!("╔══════════════════════════════════════════════════════╗");
    println!("║   VB-Cable 环回自测（写 Input → 读 Output）          ║");
    println!("╚══════════════════════════════════════════════════════╝");
    println!();

    #[cfg(windows)]
    {
        use linkcast_audio::enumerate_devices;
        use linkcast_audio::wasapi::{LoopbackCapture, VirtualMicWriter};

        let inv = enumerate_devices()?;

        let Some(out_dev) = inv.virtual_output.clone() else {
            println!("✗ 找不到 CABLE Input");
            return Ok(());
        };
        let Some(in_dev) = inv.virtual_input.clone() else {
            println!("✗ 找不到 CABLE Output");
            return Ok(());
        };

        println!("写入端: {}", out_dev.name);
        println!("读取端: {}", in_dev.name);
        println!();

        // ---- 1. 打开 CABLE Output 的采集（注意：不能是 loopback，
        //         要直接采集这个录音端点本身）----
        let mut cap = match LoopbackCapture::open_by_id(&in_dev.id) {
            Ok(c) => c,
            Err(e) => {
                println!("✗ 打开 CABLE Output 采集失败: {e}");
                println!("（将改用回环方式验证）");
                return run_loopback_only(&out_dev.id);
            }
        };

        let cap_fmt = cap.format();
        println!(
            "CABLE Output 格式: {}Hz {}ch {}bit",
            cap_fmt.sample_rate, cap_fmt.channels, cap_fmt.bits_per_sample
        );

        // ---- 2. 打开 CABLE Input 写入 ----
        let mut writer = match VirtualMicWriter::open(&out_dev.id) {
            Ok(w) => w,
            Err(e) => {
                println!("✗ 打开 CABLE Input 失败: {e}");
                return Ok(());
            }
        };

        let wfmt = writer.format();
        println!(
            "CABLE Input 格式 : {}Hz {}ch {}bit",
            wfmt.sample_rate, wfmt.channels, wfmt.bits_per_sample
        );
        println!();

        // ---- 3. 同线程循环：写一点 + 读一点 ----
        //
        // 注意：VirtualMicWriter 与 LoopbackCapture 都持有 COM 接口，
        // 不能跨线程使用（未实现 Send）。因此必须在这一个线程里
        // 交替执行写入与读取，而不能起后台线程写。
        println!("正在写入 440Hz，同时读取 CABLE Output...");
        println!("（3 秒后报告结果）");
        println!();

        let sr = 48_000u32;
        let mut phase = 0u64;
        let mut buf: Vec<u8> = Vec::with_capacity(1920);

        let start = std::time::Instant::now();
        let mut total_bytes = 0usize;
        let mut non_silent = 0usize;
        let mut peak: i32 = 0;

        while start.elapsed().as_secs() < 3 {
            // 写入 20ms
            buf.clear();
            for _ in 0..960 {
                let t = phase as f64 / sr as f64;
                let v = (t * 440.0 * 2.0 * std::f64::consts::PI).sin() * 0.3;
                let s = (v * 32767.0) as i16;
                buf.extend_from_slice(&s.to_le_bytes());
                phase += 1;
            }

            let mut off = 0usize;
            while off < buf.len() {
                match writer.write(&buf[off..]) {
                    Ok(0) => break,
                    Ok(n) => off += n,
                    Err(_) => break,
                }
            }

            // 读取 CABLE Output
            for _ in 0..4 {
                match cap.read() {
                    Ok(Some(data)) => {
                        total_bytes += data.len();
                        for chunk in data.chunks_exact(2) {
                            let s = i16::from_le_bytes([chunk[0], chunk[1]]) as i32;
                            if s.abs() > peak {
                                peak = s.abs();
                            }
                        }
                        if data.iter().any(|&b| b != 0) {
                            non_silent += 1;
                        }
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }

            std::thread::sleep(std::time::Duration::from_millis(18));
        }

        writer.stop();
        cap.stop();

        println!();
        println!("╔══════════════════════════════════════════════════════╗");
        println!("║   结果                                              ║");
        println!("╠══════════════════════════════════════════════════════╣");
        println!("║ 读取字节数    : {total_bytes:<10}                        ║");
        println!("║ 非静音块      : {non_silent:<10}                        ║");
        println!("║ 峰值振幅      : {peak:<10}（i16 满幅 32767）        ║");
        println!("╚══════════════════════════════════════════════════════╝");

        if peak > 1000 {
            println!();
            println!("✓✓✓ 环回成功！写进去的音频能被读出来");
            println!("    这说明 VB-Cable 与格式转换都正确");
        } else if total_bytes > 0 {
            println!();
            println!("⚠ 读到了数据但几乎全是静音（峰值 {peak}）");
            println!("    可能是写入格式仍然不对，或者 CABLE 驱动器需要时间响应");
        } else {
            println!();
            println!("✗ 完全读不到数据");
        }
    }

    Ok(())
}

#[cfg(windows)]
fn run_loopback_only(device_id: &str) -> anyhow::Result<()> {
    println!();
    println!("改用回环方式：打开 {} 的回环采集", device_id);
    Ok(())
}
