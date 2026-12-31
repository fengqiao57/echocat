//! 首次使用引导
//!
//! # 为什么需要
//!
//! 本产品的核心体验依赖两个第三方组件（OBS 虚拟摄像头、VB-Cable 虚拟声卡）。
//! 用户第一次打开时如果没装，会看到"摄像头输出未就绪"却不知道该做什么。
//!
//! 引导的责任：把「缺什么」和「怎么做」讲清楚到不需要搜索文档。
//!
//! # 设计原则
//!
//! - **只显示当前真正缺的步骤**（装好了就不再打扰）
//! - **每步都可一键跳转下载**
//! - **不阻塞主流程**（用户可以先用聊天/文件功能，不必强制装完）

use serde::{Deserialize, Serialize};

/// 引导步骤状态。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OnboardingStep {
    /// 步骤标识
    pub id: String,
    pub title: String,
    pub description: String,
    /// 是否已完成
    pub done: bool,
    /// 是否需要用户操作（未完成时才显示）
    pub action_label: Option<String>,
    /// 下载/帮助链接
    pub url: Option<String>,
}

/// 完整的引导清单。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Onboarding {
    pub steps: Vec<OnboardingStep>,
    /// 是否全部完成
    pub complete: bool,
}

/// 根据环境检测结果生成引导。
///
/// 顺序固定为：装 OBS → 装 VB-Cable → 同一 Wi-Fi → 连接手机。
/// 前两步是「缺什么装什么」，第 3、4 步依赖手机侧，无法直接探测 Wi-Fi，
/// 用「发现手机 / 已连接」作为完成依据。
pub fn build_onboarding(
    obs_camera: bool,
    virtual_audio: bool,
    phone_seen: bool,
    phone_connected: bool,
) -> Onboarding {
    let steps = vec![
        OnboardingStep {
            id: "obs".into(),
            title: "安装 OBS Studio（提供虚拟摄像头）".into(),
            description: "内置环境版会自动静默安装；如自动安装被取消，可点右侧「安装 OBS」重试。".into(),
            done: obs_camera,
            action_label: if obs_camera {
                None
            } else {
                Some("安装 OBS".into())
            },
            url: if obs_camera {
                None
            } else {
                Some("https://obsproject.com/download".into())
            },
        },
        OnboardingStep {
            id: "vbcable".into(),
            title: "安装 VB-Cable（提供虚拟声卡）".into(),
            description: "内置环境版会自动静默安装（需允许管理员授权）；如自动安装被取消，可点右侧「安装 VB-Cable」重试。装完如未出现 CABLE 设备请重启电脑。".into(),
            done: virtual_audio,
            action_label: if virtual_audio {
                None
            } else {
                Some("安装 VB-Cable".into())
            },
            url: if virtual_audio {
                None
            } else {
                Some("https://vb-audio.com/Cable/".into())
            },
        },
        OnboardingStep {
            id: "same_wifi".into(),
            title: "让手机和电脑连到同一网络".into(),
            description: "Wi-Fi：手机和电脑连同一个路由器（公司网络开了 AP 隔离时会互相发现不了）。没有 Wi-Fi 时：用数据线连接手机，并在手机上开启「USB 网络共享」，电脑会自动出现「数据线连接的手机」".into(),
            done: phone_seen || phone_connected,
            action_label: None,
            url: None,
        },
        OnboardingStep {
            id: "connect_phone".into(),
            title: "连接手机".into(),
            description: "打开手机上的传声猫，在电脑「附近的手机」里点它，手机上点「允许」".into(),
            done: phone_connected,
            action_label: None,
            url: None,
        },
    ];

    let complete = steps.iter().all(|s| s.done);

    Onboarding { steps, complete }
}

/// 当前需要用户处理的第一步（给 UI 高亮用）。
pub fn next_action(onboarding: &Onboarding) -> Option<&OnboardingStep> {
    onboarding.steps.iter().find(|s| !s.done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_missing_shows_two_downloads() {
        let ob = build_onboarding(false, false, false, false);
        assert!(!ob.complete);
        let downloads: Vec<_> = ob
            .steps
            .iter()
            .filter(|s| s.url.is_some())
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(downloads, vec!["obs", "vbcable"]);
    }

    #[test]
    fn steps_are_in_expected_order() {
        let ob = build_onboarding(false, false, false, false);
        let ids: Vec<_> = ob.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["obs", "vbcable", "same_wifi", "connect_phone"]);
    }

    #[test]
    fn all_ready_is_complete() {
        let ob = build_onboarding(true, true, true, true);
        assert!(ob.complete, "全部就绪时引导应完成");
        assert!(ob.steps.iter().all(|s| s.done));
    }

    #[test]
    fn partial_shows_only_missing_action() {
        // OBS 已就绪、VB-Cable 缺失、手机已连接
        let ob = build_onboarding(true, false, true, true);
        let missing: Vec<_> = ob.steps.iter().filter(|s| !s.done).collect();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].id, "vbcable");
        assert!(missing[0].url.is_some(), "缺失的安装步骤应带下载链接");
    }

    #[test]
    fn next_action_points_to_first_incomplete() {
        let ob = build_onboarding(false, false, false, false);
        let next = next_action(&ob).expect("应有下一步");
        assert_eq!(next.id, "obs");
    }

    #[test]
    fn complete_has_no_next_action() {
        let ob = build_onboarding(true, true, true, true);
        assert!(next_action(&ob).is_none());
    }

    #[test]
    fn steps_have_clear_chinese() {
        let ob = build_onboarding(false, false, false, false);
        for s in &ob.steps {
            assert!(!s.title.is_empty());
            assert!(!s.description.is_empty());
            // 标题不应含英文占位符
            assert!(!s.title.contains("TODO"));
        }
    }
}
