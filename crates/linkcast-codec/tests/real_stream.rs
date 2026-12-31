//! 用真实 H.264 码流验证解析逻辑
//!
//! 码流由 FFmpeg 生成（1280x720，30fps，GOP=30，无 B 帧）。
//! 这正是本项目协商出的编码参数形态。

use linkcast_codec::h264::{parse_sps_dimensions, split_annexb, NalType, ParameterSets};

fn load_test_stream() -> Option<Vec<u8>> {
    let path = std::env::temp_dir().join("linkcast-h264-test").join("test.h264");
    std::fs::read(path).ok()
}

#[test]
fn parses_real_sps_dimensions() {
    let Some(data) = load_test_stream() else {
        eprintln!("跳过：找不到测试码流");
        return;
    };

    let nals = split_annexb(&data);
    assert!(!nals.is_empty(), "应能从真实码流中分出 NAL 单元");
    println!("共 {} 个 NAL 单元", nals.len());

    let sps = nals
        .iter()
        .find(|n| n.nal_type == NalType::Sps)
        .expect("Annex-B 码流必须含 SPS");

    println!("SPS 长度: {} 字节", sps.data.len());
    let (w, h) = parse_sps_dimensions(sps.data).expect("SPS 应能解析出分辨率");
    println!("解析分辨率: {w}x{h}");

    assert_eq!(w, 1280, "宽度应为 1280");
    assert_eq!(h, 720, "高度应为 720");
}

#[test]
fn real_stream_structure_is_correct() {
    let Some(data) = load_test_stream() else {
        eprintln!("跳过");
        return;
    };

    let nals = split_annexb(&data);
    let mut counts = std::collections::HashMap::new();
    for n in &nals {
        *counts.entry(format!("{:?}", n.nal_type)).or_insert(0) += 1;
    }
    println!("NAL 类型统计: {counts:?}");

    // 必须包含参数集
    assert!(
        nals.iter().any(|n| n.nal_type == NalType::Sps),
        "应含 SPS"
    );
    assert!(
        nals.iter().any(|n| n.nal_type == NalType::Pps),
        "应含 PPS"
    );

    // 1 秒 30 帧，GOP=30，应有多个 IDR/slice
    let slices = nals
        .iter()
        .filter(|n| matches!(n.nal_type, NalType::Idr | NalType::Slice))
        .count();
    assert!(slices >= 25, "1 秒 30 帧应有约 30 个切片，实际 {slices}");
}

#[test]
fn parameter_sets_extracted_from_real_stream() {
    let Some(data) = load_test_stream() else {
        eprintln!("跳过");
        return;
    };

    let mut ps = ParameterSets::default();
    ps.update(&data);

    assert!(ps.is_complete(), "真实码流应能提取到 SPS+PPS");
    assert!(!ps.sps.is_empty());
    assert!(!ps.pps.is_empty());
    println!("SPS {} 字节, PPS {} 字节", ps.sps.len(), ps.pps.len());

    // 注入参数集后，解码器能立即识别码流
    let frame = vec![0u8, 0, 0, 1, 0x65, 0x88];
    let with_ps = ps.prefix_frame(&frame);
    assert!(with_ps.len() > frame.len() + ps.sps.len());
}

#[test]
fn nal_boundaries_are_accurate() {
    let Some(data) = load_test_stream() else {
        eprintln!("跳过");
        return;
    };

    let nals = split_annexb(&data);

    // 所有 NAL 拼接回去（加回起始码）应等于原始数据长度（允许尾部零差异）
    let rebuilt_len: usize = nals.iter().map(|n| n.data.len() + 4).sum();
    let diff = (data.len() as i64 - rebuilt_len as i64).abs();
    assert!(
        diff < 64,
        "重组长度应与原数据接近：原 {} 重组 {} (差 {diff})",
        data.len(),
        rebuilt_len
    );

    // 每个 NAL 都不应包含内部的 00 00 01 序列（否则说明分割错误）
    for (i, n) in nals.iter().enumerate() {
        let has_inner_sc = n
            .data
            .windows(3)
            .any(|w| w == [0, 0, 1]);
        assert!(
            !has_inner_sc,
            "第 {i} 个 NAL 内部仍含起始码，说明分割不完整"
        );
    }
}

#[test]
fn no_panic_on_corrupted_stream() {
    let Some(data) = load_test_stream() else {
        eprintln!("跳过");
        return;
    };

    // 随机破坏数据，确保不 panic（网络传输中会遇到）
    for cut in [10usize, 100, 1000, data.len() / 2] {
        if cut < data.len() {
            let truncated = &data[..cut];
            let _ = split_annexb(truncated);
        }
    }

    // 逐字节破坏
    for pos in (0..data.len()).step_by(500) {
        let mut corrupted = data.clone();
        corrupted[pos] ^= 0xFF;
        let _ = split_annexb(&corrupted);
    }
}
