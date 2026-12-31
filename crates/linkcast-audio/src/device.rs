//! 音频设备枚举
//!
//! 用户需要知道「我的电脑上有哪些声卡、哪个是虚拟声卡」。
//! 这是本项目最容易让用户困惑的一步，所以枚举结果必须说人话：
//! 不能只给一串 GUID，而要给出「CABLE Input（虚拟扬声器）」这样的可读描述。

use serde::{Deserialize, Serialize};

/// 设备在链路中的角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    /// 麦克风（采集）
    Microphone,
    /// 扬声器（播放）
    Speaker,
    /// 虚拟声卡的播放端。写入它的声音会被视为「麦克风输入」——
    /// 这是把手机麦克风变成 PC 麦克风的关键。
    VirtualOutput,
    /// 虚拟声卡的录音端。会议软件选择它作为麦克风。
    VirtualInput,
}

impl DeviceKind {
    /// 面向用户的中文说明。
    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::Microphone => "麦克风",
            Self::Speaker => "扬声器",
            Self::VirtualOutput => "虚拟扬声器",
            Self::VirtualInput => "虚拟麦克风",
        }
    }
}

/// 一个音频设备。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioDevice {
    /// 设备唯一 ID（Windows 下是 endpoint ID 字符串）
    pub id: String,
    /// 友好名称，如「CABLE Input (VB-Audio Virtual Cable)」
    pub name: String,
    pub kind: DeviceKind,
    /// 是否为默认设备
    pub is_default: bool,
    /// 是否处于启用状态
    pub is_active: bool,
}

impl AudioDevice {
    /// 是否为 LinkCast 需要使用的虚拟声卡。
    ///
    /// VB-Cable 安装后会产生两个端点：
    /// - `CABLE Input`：播放端，LinkCast 往里写手机麦克风的声音
    /// - `CABLE Output`：录音端，会议软件选它作为麦克风
    pub fn is_vb_cable(&self) -> bool {
        let n = self.name.to_lowercase();
        n.contains("cable input")
            || n.contains("cable output")
            || n.contains("vb-audio")
            || n.contains("vb audio")
    }

    /// 是否为 VoiceMeeter（另一种常见的虚拟声卡）。
    pub fn is_voicemeeter(&self) -> bool {
        self.name.to_lowercase().contains("voicemeeter")
    }

    /// 按名称推断这是 CABLE Input 还是 CABLE Output。
    pub fn detect_cable_role(name: &str) -> Option<DeviceKind> {
        let n = name.to_lowercase();
        if n.contains("cable input") {
            Some(DeviceKind::VirtualOutput)
        } else if n.contains("cable output") {
            Some(DeviceKind::VirtualInput)
        } else {
            None
        }
    }
}

/// 设备清单。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeviceInventory {
    pub microphones: Vec<AudioDevice>,
    pub speakers: Vec<AudioDevice>,
    /// 找到的虚拟声卡播放端（写入目标）
    pub virtual_output: Option<AudioDevice>,
    /// 找到的虚拟声卡录音端（会议软件要选的那个）
    pub virtual_input: Option<AudioDevice>,
}

impl DeviceInventory {
    /// 虚拟声卡是否齐备。
    pub fn has_virtual_cable(&self) -> bool {
        self.virtual_output.is_some() && self.virtual_input.is_some()
    }

    /// 生成一句可操作的中文指引。
    pub fn guidance(&self) -> String {
        match (&self.virtual_output, &self.virtual_input) {
            (Some(_), Some(_)) => {
                "虚拟声卡已就绪：请在会议软件中把麦克风选为「CABLE Output」".into()
            }
            (None, None) => "未检测到虚拟声卡，请先安装 VB-Cable".into(),
            _ => "虚拟声卡只检测到一半，建议重装 VB-Cable 并重启".into(),
        }
    }
}

/// 音频设备名 → 设备类型的推断。
///
/// 用于跨平台测试：不依赖真实硬件也能验证分类逻辑是否正确。
pub fn classify_device(name: &str, is_capture: bool) -> DeviceKind {
    if let Some(kind) = AudioDevice::detect_cable_role(name) {
        return kind;
    }
    if is_capture {
        DeviceKind::Microphone
    } else {
        DeviceKind::Speaker
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_cable_input_as_virtual_output() {
        let k = classify_device("CABLE Input (VB-Audio Virtual Cable)", false);
        assert_eq!(k, DeviceKind::VirtualOutput);
    }

    #[test]
    fn detects_cable_output_as_virtual_input() {
        let k = classify_device("CABLE Output (VB-Audio Virtual Cable)", true);
        assert_eq!(k, DeviceKind::VirtualInput);
    }

    #[test]
    fn normal_mic_classified_as_microphone() {
        let k = classify_device("Microphone (Realtek(R) Audio)", true);
        assert_eq!(k, DeviceKind::Microphone);
    }

    #[test]
    fn normal_speaker_classified_as_speaker() {
        let k = classify_device("Speakers (Realtek(R) Audio)", false);
        assert_eq!(k, DeviceKind::Speaker);
    }

    #[test]
    fn case_insensitive_detection() {
        assert_eq!(
            classify_device("cable input", false),
            DeviceKind::VirtualOutput
        );
        assert_eq!(
            classify_device("CABLE OUTPUT", true),
            DeviceKind::VirtualInput
        );
    }

    #[test]
    fn voicemeeter_detected() {
        let dev = AudioDevice {
            id: "x".into(),
            name: "VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)".into(),
            kind: DeviceKind::Speaker,
            is_default: false,
            is_active: true,
        };
        assert!(dev.is_voicemeeter());
        assert!(dev.is_vb_cable(), "VoiceMeeter 也属于 VB-Audio 家族");
    }

    #[test]
    fn inventory_guidance_when_ready() {
        let mut inv = DeviceInventory::default();
        inv.virtual_output = Some(AudioDevice {
            id: "o".into(),
            name: "CABLE Input".into(),
            kind: DeviceKind::VirtualOutput,
            is_default: false,
            is_active: true,
        });
        inv.virtual_input = Some(AudioDevice {
            id: "i".into(),
            name: "CABLE Output".into(),
            kind: DeviceKind::VirtualInput,
            is_default: false,
            is_active: true,
        });
        assert!(inv.has_virtual_cable());
        assert!(inv.guidance().contains("CABLE Output"));
    }

    #[test]
    fn inventory_guidance_when_missing() {
        let inv = DeviceInventory::default();
        assert!(!inv.has_virtual_cable());
        assert!(inv.guidance().contains("VB-Cable"));
    }

    #[test]
    fn inventory_guidance_when_partial() {
        let mut inv = DeviceInventory::default();
        inv.virtual_output = Some(AudioDevice {
            id: "o".into(),
            name: "CABLE Input".into(),
            kind: DeviceKind::VirtualOutput,
            is_default: false,
            is_active: true,
        });
        assert!(!inv.has_virtual_cable());
        assert!(inv.guidance().contains("一半"));
    }

    #[test]
    fn labels_are_chinese() {
        assert_eq!(DeviceKind::Microphone.label_zh(), "麦克风");
        assert_eq!(DeviceKind::VirtualInput.label_zh(), "虚拟麦克风");
    }
}
