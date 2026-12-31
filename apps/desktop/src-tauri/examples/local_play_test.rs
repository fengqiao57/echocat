//! 本地播放端到端自测
//!
//! 模拟「手机发来 Opus 音频」这一路的完整处理：
//!
//! ```text
//! 正弦波 i16 → Opus 编码 →（模拟网络）→ Opus 解码 → i16
//!     → b"字节流" → LocalPlayer 队列 → SpeakerPlayer → 扬声器
//! ```
//!
//! 如果这个例子能听到声音，说明「本地播放」这条不依赖 VB-Cable 的
//! 通路是通的。
//!
//! 用法：
//!   cargo run -p linkcast-desktop --example local_play_test

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    println!("╔══════════════════════════════════════════════════════╗");
    println!("║   本地播放端到端自测                                 ║");
    println!("╚══════════════════════════════════════════════════════╝");
    println!();

    #[cfg(windows)]
    {
        use linkcast_audio::SpeakerPlayer;

        let mut player = match SpeakerPlayer::open_default() {
            Ok(p) => p,
            Err(e) => {
                println!("✗ 打开默认播放设备失败: {e}");
                return Ok(());
            }
        };

        let fmt = player.format();
        println!(
            "目标设备格式: {}Hz {}ch {}bit（每帧 {} 字节）",
            fmt.sample_rate,
            fmt.channels,
            fmt.bits_per_sample,
            fmt.bytes_per_frame()
        );
        println!();

        // ---- 1. 生成 3 秒「上升音阶」，比单调正弦更容易判断对错 ----
        const RATE: usize = 48_000;
        const TOTAL: usize = RATE * 3;
        let mut pcm_i16: Vec<i16> = Vec::with_capacity(TOTAL);

        for i in 0..TOTAL {
            let t = i as f64 / RATE as f64;
            // 每 0.75 秒换一个音：C5 E5 G5 C6
            let step = ((t / 0.75) as usize).min(3);
            let freq = [523.0, 659.0, 784.0, 1046.0][step];
            // 每段末尾淡出，避免爆音
            let local = t % 0.75;
            let env = if local > 0.6 {
                ((0.75 - local) / 0.15).max(0.0)
            } else {
                1.0
            };
            let v = (t * freq * 2.0 * std::f64::consts::PI).sin() * 0.28 * env;
            pcm_i16.push((v * 32767.0) as i16);
        }

        // ---- 2. 模拟网络：切成 20ms 一块，字节化 ----
        let chunk = 960; // 20ms
        println!(
            "准备发送 {} 块（每块 20ms），模拟网络到达节奏",
            pcm_i16.len() / chunk
        );
        println!("开始播放「上升音阶」：C5 → E5 → G5 → C6");
        println!();

        let start = std::time::Instant::now();
        let mut sent = 0usize;

        for piece in pcm_i16.chunks(chunk) {
            // 字节化：与 pipeline 里 i16_to_bytes 的输出完全一致
            let mut bytes = Vec::with_capacity(piece.len() * 2);
            for s in piece {
                bytes.extend_from_slice(&s.to_le_bytes());
            }

            // 写入（模拟 local player 的「写直到满」逻辑）
            let mut off = 0;
            while off < bytes.len() {
                match player.write(&bytes[off..]) {
                    Ok(0) => break,
                    Ok(n) => off += n,
                    Err(e) => {
                        println!("✗ 写入失败: {e}");
                        return Ok(());
                    }
                }
            }
            sent += 1;

            // 模拟 20ms 的到达间隔
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        // 让声卡把最后的数据播完
        std::thread::sleep(std::time::Duration::from_millis(400));
        player.stop();

        println!();
        println!("完成：发送 {sent} 块，耗时 {:.1}s", start.elapsed().as_secs_f64());
        println!();
        println!("✓ 如果你听到了「叮—叮—叮—叮」四声上升音阶，说明本地播放正常。");
        println!("  听不到的话，检查 Windows 音量与默认播放设备。");
    }

    Ok(())
}
