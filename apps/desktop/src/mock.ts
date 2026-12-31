/**
 * 设计预览入口：在没有 Tauri 的浏览器里用 mock 数据渲染完整界面。
 * 仅用于设计验收与视觉走查，不打包进发布产物。
 */
import "./app.css";
import { MOCK_QR_SVG } from "./mock-qr";

type Any = any;

// ---- mock 数据（结构与 Rust 侧一致）----
const device = {
  id: "pc-001",
  name: "DESKTOP-4AC50LL 的电脑",
  role: "desktop",
  capabilities: { camera: false, microphone: false, speaker: false, system_audio: true },
  platform: "windows",
  app_version: "0.1.0",
  protocol_version: 1,
};

const phones = [
  {
    device: {
      id: "ph-001",
      name: "小明的小米 14",
      role: "phone",
      capabilities: { camera: true, microphone: true, speaker: true, system_audio: false },
      platform: "android",
      app_version: "0.1.0",
      protocol_version: 1,
    },
    address: "192.168.1.23:47120",
    requires_pairing: true,
    busy: false,
    last_seen_ms: Date.now() - 1200,
  },
  {
    device: {
      id: "ph-002",
      name: "iPhone 15 Pro",
      role: "phone",
      capabilities: { camera: true, microphone: true, speaker: false, system_audio: false },
      platform: "ios",
      app_version: "0.1.0",
      protocol_version: 1,
    },
    address: "192.168.1.51:47120",
    requires_pairing: true,
    busy: true,
    last_seen_ms: Date.now() - 4500,
  },
];

const streamingSession = {
  state: "streaming",
  video: { width: 1920, height: 1080, fps: 30, bitrate: 4000000 },
  features: { camera: true, microphone: true, speaker: true },
  latency_ms: 38,
  fps: 30,
};

// 放置到全局，供 App.svelte 的 store 模块读取
(window as Any).__LINKCAST_MOCK__ = {
  bootstrap: {
    device,
    pairingCode: "482913",
    localIp: "192.168.1.10",
    session: { state: "idle" },
    phones,
    version: "0.1.0",
  },
  phones,
  session: streamingSession,
  pipelineStats: {
    packets_received: 18432,
    video_frames_in: 892,
    audio_frames_in: 1450,
    jitter_depth_ms: 24,
    video_output_active: true,
    audio_output_active: true,
    loopback_active: true,
  },
  pairingQrSvg: MOCK_QR_SVG,
  onboarding: {
    complete: false,
    steps: [
      { id: "same_wifi", title: "让手机和电脑连同一个 Wi-Fi", description: "打开手机上的 LinkCast，它会自动出现在电脑的设备列表里", done: true, action_label: null, url: null },
      { id: "obs", title: "安装 OBS Studio（提供虚拟摄像头）", description: "安装后重启一次，会议软件里就会出现「OBS Virtual Camera」", done: true, action_label: null, url: null },
      { id: "vbcable", title: "安装 VB-Cable（提供虚拟声卡）", description: "安装后重启一次，会议软件里就能选「CABLE Output」作为麦克风", done: false, action_label: "下载 VB-Cable", url: "https://vb-audio.com/Cable/" },
      { id: "meeting", title: "在会议软件里选择设备", description: "摄像头选「OBS Virtual Camera」，麦克风选「CABLE Output」", done: false, action_label: null, url: null },
    ],
  },
};

// 用真实组件渲染（store 已在 mock 模式下自动读取上面的数据）
import App from "./App.svelte";

const app = new App({
  target: document.getElementById("app")!,
});

export default app;
