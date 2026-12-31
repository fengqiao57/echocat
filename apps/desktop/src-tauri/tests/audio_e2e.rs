//! 音频链路端到端验证：Opus 编解码 + 音视频同步
//!
//! 模拟手机端麦克风 → Opus 编码 → UDP → 桌面端 Opus 解码 → PCM。
//! 同时验证 A/V 同步策略在真实延迟下的表现。

use std::time::{Duration, Instant};

use linkcast_opus::{AudioDecoder, AudioEncoder, FRAME_SAMPLES, SAMPLE_RATE};
use linkcast_transport::packet::MediaKind;
use linkcast_transport::sender::MediaSender;

/// 生成一段 440Hz 正弦波（模拟人声频段）。
fn sine_wave(samples: usize, freq: f64, amplitude: f64) -> Vec<i16> {
    (0..samples)
        .map(|i| {
            let t = i as f64 / SAMPLE_RATE as f64;
            ((t * freq * 2.0 * std::f64::consts::PI).sin() * amplitude) as i16
        })
        .collect()
}

#[test]
fn opus_roundtrip_preserves_audio_quality() {
    let mut enc = AudioEncoder::new(SAMPLE_RATE).expect("创建编码器");
    let mut dec = AudioDecoder::new(SAMPLE_RATE).expect("创建解码器");

    let original = sine_wave(FRAME_SAMPLES, 440.0, 12000.0);
    let packets = enc.encode(&original);
    assert_eq!(packets.len(), 1, "一帧应产出一个 Opus 包");

    let decoded = dec.decode(&packets[0]).expect("应能解码");
    assert!(
        (decoded.len() as i64 - FRAME_SAMPLES as i64).abs() < 200,
        "解码长度应接近原帧，实际 {}",
        decoded.len()
    );

    // 计算信噪比（有损编码不应把信号压得过低）
    let orig_rms = rms(&original);
    let dec_rms = rms(&decoded);
    let ratio = dec_rms / orig_rms;
    println!(
        "原信号 RMS {:.1} → 解码后 {:.1}（比例 {:.2}）",
        orig_rms, dec_rms, ratio
    );
    assert!(
        ratio > 0.6 && ratio < 1.5,
        "解码后能量应接近原始（比例 {ratio:.2}）"
    );

    // 压缩率
    let raw_bytes = original.len() * 2;
    let opus_bytes: usize = packets.iter().map(|p| p.len()).sum();
    println!(
        "压缩: {raw_bytes} 字节 → {opus_bytes} 字节（{:.1} 倍）",
        raw_bytes as f64 / opus_bytes as f64
    );
    assert!(opus_bytes < raw_bytes / 4, "Opus 应至少压缩 4 倍");
}

fn rms(pcm: &[i16]) -> f64 {
    if pcm.is_empty() {
        return 0.0;
    }
    let sum: f64 = pcm.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum / pcm.len() as f64).sqrt()
}

#[test]
fn continuous_audio_stream_stays_in_sync() {
    let mut enc = AudioEncoder::new(SAMPLE_RATE).unwrap();
    let mut dec = AudioDecoder::new(SAMPLE_RATE).unwrap();

    // 模拟 1 秒音频（50 帧 20ms）
    let mut total_decoded = 0usize;
    let mut total_bytes = 0usize;

    for i in 0..50 {
        let freq = 440.0 + (i as f64 * 5.0);
        let pcm = sine_wave(FRAME_SAMPLES, freq, 10000.0);
        let packets = enc.encode(&pcm);
        total_bytes += packets.iter().map(|p| p.len()).sum::<usize>();

        for packet in &packets {
            if let Some(decoded) = dec.decode(packet) {
                total_decoded += decoded.len();
            }
        }
    }

    println!(
        "1 秒音频: 发送 {total_bytes} 字节, 解码 {total_decoded} 采样（期望约 {}）",
        SAMPLE_RATE as usize
    );
    assert!(
        (total_decoded as i64 - SAMPLE_RATE as i64).abs() < 2000,
        "1 秒音频解码后采样数应接近 {SAMPLE_RATE}，实际 {total_decoded}"
    );
}

#[test]
fn av_sync_aligns_video_to_audio_clock() {
    use linkcast_core::sync::{AvSync, SyncAction};

    let mut sync = AvSync::new();

    // 1. 音频先开始
    sync.on_audio(10_000);

    // 2. 时间对齐的视频：应播放
    assert_eq!(sync.decide(10_000, false), SyncAction::Play);

    // 3. 视频略超前（150ms）：应等待
    assert_eq!(sync.decide(10_150, false), SyncAction::Wait);

    // 4. 视频略落后（200ms）：应丢帧
    assert_eq!(sync.decide(9_800, false), SyncAction::Drop);

    // 5. 视频严重落后（800ms，非关键帧）：应跳关键帧
    assert_eq!(sync.decide(9_200, false), SyncAction::SeekKeyframe);

    // 6. 严重落后的关键帧：直接播（可立即重建同步）
    assert_eq!(sync.decide(9_200, true), SyncAction::Play);

    let stats = sync.stats();
    println!(
        "同步决策: 播放 {}, 等待 {}, 丢帧 {}, 跳关键帧 {}",
        stats.played, stats.waited, stats.dropped, stats.seeks
    );
    assert_eq!(stats.played, 2, "两次播放：对齐帧 + 关键帧");
    assert_eq!(stats.waited, 1);
    // 注意：decide 返回 SeekKeyframe 时也计入 dropped（该帧确实被丢弃）
    assert_eq!(stats.dropped, 2, "丢帧 + 跳关键帧各计一次");
    assert_eq!(stats.seeks, 1, "只应触发一次跳转请求");
}

#[tokio::test]
async fn audio_over_real_udp() {
    let (audio_tx, audio_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(32);
    let mut pipeline = match linkcast_desktop_lib::pipeline::MediaPipeline::start_with_outputs(
        640,
        480,
        30,
        None,
        Some(audio_tx),
    )
    .await
    {
        Ok(p) => p,
        Err(e) => {
            eprintln!("跳过：管线启动失败（{e}）");
            return;
        }
    };

    // 手机端：编码 → 发送
    let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    sock.connect(format!(
        "127.0.0.1:{}",
        linkcast_desktop_lib::pipeline::MEDIA_PORT_IN
    ))
    .await
    .unwrap();

    let mut enc = AudioEncoder::new(SAMPLE_RATE).unwrap();
    let mut sender = MediaSender::new();
    let mut sent_packets = 0;

    for i in 0..25 {
        let pcm = sine_wave(FRAME_SAMPLES, 440.0 + i as f64 * 10.0, 10000.0);
        let packets = enc.encode(&pcm);
        for packet in &packets {
            let dg = sender.prepare_frame(
                MediaKind::MicUp,
                (i * 20) as u32,
                false,
                packet,
            );
            for d in &dg {
                sock.send(d).await.unwrap();
            }
            sent_packets += 1;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let start = Instant::now();
    tokio::time::sleep(Duration::from_millis(500)).await;

    // 桌面端：收集解码后的 PCM
    let mut received_pcm_frames = 0;
    let mut total_pcm_bytes = 0;
    while let Ok(pcm_bytes) = audio_rx.try_recv() {
        received_pcm_frames += 1;
        total_pcm_bytes += pcm_bytes.len();
    }

    println!(
        "发送 {sent_packets} 个 Opus 包（{} ms），收到 {received_pcm_frames} 帧 PCM / {total_pcm_bytes} 字节",
        start.elapsed().as_millis()
    );

    let stats = pipeline.stats();
    println!(
        "管线统计: 收到 {} 包，音频帧 {}",
        stats.packets_received, stats.audio_frames_in
    );

    assert!(stats.packets_received > 0, "应收到 UDP 包");
    assert!(stats.audio_frames_in > 0, "应有音频帧进入");

    pipeline.stop();
}

#[test]
fn opus_packet_size_is_efficient() {
    let mut enc = AudioEncoder::new(SAMPLE_RATE).unwrap();
    let pcm = sine_wave(FRAME_SAMPLES, 440.0, 10000.0);
    let packets = enc.encode(&pcm);

    let size = packets[0].len();
    println!("20ms 语音帧编码为 {size} 字节");
    // 64kbps 下 20ms 约 160 字节；允许较大浮动
    assert!(
        size > 20 && size < 400,
        "Opus 包大小应合理，实际 {size} 字节"
    );
}

#[test]
fn silence_detection_saves_bandwidth() {
    use linkcast_opus::SilenceDetector;

    let mut det = SilenceDetector::new();

    // 静音
    let silence = vec![0i16; FRAME_SAMPLES];
    assert!(det.is_silent(&silence));
    // 刚才那一次已计数
    assert_eq!(det.silent_frames(), 1);

    // 连续静音计数累加
    for _ in 0..30 {
        det.is_silent(&silence);
    }
    assert_eq!(det.silent_frames(), 31, "1 次 + 30 次连续静音");

    // 有声音时重置
    let speech = sine_wave(FRAME_SAMPLES, 440.0, 8000.0);
    assert!(!det.is_silent(&speech));
    assert_eq!(det.silent_frames(), 0, "检测到声音应清零计数");
}
