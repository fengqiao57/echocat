//! 音频设备枚举的真实集成测试
//!
//! 这些测试会**实际调用 Windows WASAPI**，
//! 验证能否正确识别本机的麦克风、扬声器与虚拟声卡。
//!
//! 在没有音频设备的 CI 环境中，测试会跳过而非失败。

#![cfg(windows)]

use linkcast_audio::device::DeviceKind;
use linkcast_audio::enumerate_devices;

#[test]
fn enumerates_real_devices() {
    let inv = enumerate_devices().expect("WASAPI 枚举不应失败");

    println!("=== 麦克风 ({}) ===", inv.microphones.len());
    for d in &inv.microphones {
        println!(
            "  {:<50} kind={:?} default={}",
            d.name, d.kind, d.is_default
        );
    }

    println!("=== 扬声器 ({}) ===", inv.speakers.len());
    for d in &inv.speakers {
        println!(
            "  {:<50} kind={:?} default={}",
            d.name, d.kind, d.is_default
        );
    }

    println!("虚拟输出: {:?}", inv.virtual_output.as_ref().map(|d| &d.name));
    println!("虚拟输入: {:?}", inv.virtual_input.as_ref().map(|d| &d.name));
    println!("指引: {}", inv.guidance());

    // 有真实硬件的机器至少应该枚举出一个扬声器
    if !inv.speakers.is_empty() {
        assert!(
            inv.speakers.iter().any(|d| d.is_default),
            "至少应有一个默认扬声器"
        );
    }
}

#[test]
fn cable_detection_on_real_system() {
    let inv = enumerate_devices().expect("枚举失败");
    // 若本机装了 VB-Cable，必须被正确识别为虚拟设备
    if let Some(out) = &inv.virtual_output {
        assert_eq!(out.kind, DeviceKind::VirtualOutput);
        assert!(
            out.name.to_lowercase().contains("cable")
                || out.name.to_lowercase().contains("vb"),
            "被识别为虚拟输出的设备名应含 cable 或 vb，实际: {}",
            out.name
        );
    }
    if let Some(inp) = &inv.virtual_input {
        assert_eq!(inp.kind, DeviceKind::VirtualInput);
    }
}

#[test]
fn com_is_available() {
    assert!(linkcast_audio::wasapi::com_available(), "COM 应可用");
}
