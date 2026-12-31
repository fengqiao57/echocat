// Tauri 命令封装：前端唯一与 Rust 通信的入口
// 所有类型与 Rust 侧 commands.rs 保持一致

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export interface Capabilities {
  camera: boolean;
  microphone: boolean;
  speaker: boolean;
  system_audio: boolean;
}

export interface DeviceInfo {
  id: string;
  name: string;
  role: "phone" | "desktop";
  capabilities: Capabilities;
  platform: string;
  app_version: string;
  protocol_version: number;
}

export interface DiscoveredPhone {
  device: DeviceInfo;
  address: string;
  requires_pairing: boolean;
  busy: boolean;
  last_seen_ms: number;
  /** 是否经 USB 数据线网络共享发现/连接 */
  wired?: boolean;
}

export interface VideoProfile {
  width: number;
  height: number;
  fps: number;
  bitrate: number;
  rotation?: number;
  mirror?: boolean;
}

export interface FeatureSet {
  camera: boolean;
  microphone: boolean;
  speaker: boolean;
}

export type SessionState =
  | { state: "idle" }
  | { state: "connecting"; phone_name: string }
  | { state: "negotiating" }
  | {
      state: "streaming";
      video: VideoProfile;
      features: FeatureSet;
      latency_ms: number;
      fps: number;
    }
  | { state: "disconnected"; reason: string };

export interface Environment {
  obs_camera: boolean;
  virtual_audio_in: boolean;
  virtual_audio_out: boolean;
  obs_path: string | null;
  problems: string[];
}

export interface Bootstrap {
  device: DeviceInfo;
  pairingCode: string;
  localIp: string;
  session: SessionState;
  phones: DiscoveredPhone[];
  version: string;
}

export interface PairingQr {
  uri: string;
  svg: string;
  ip: string;
  code: string;
}

export interface Stats {
  latency_ms: number;
  p95_ms: number;
  fps: number;
  bitrate: number;
  dropped_frames: number;
}

export interface PipelineStats {
  packets_received: number;
  video_frames_in: number;
  audio_frames_in: number;
  jitter_depth_ms: number;
  video_output_active: boolean;
  audio_output_active: boolean;
  loopback_active: boolean;
}

export interface AutoEnvironmentResult {
  attempted: boolean;
  message: string;
}

export type CloseAction = "tray" | "quit" | "ask";

export interface AppSettings {
  close_action: CloseAction;
  autostart: boolean;
  tray_hint_shown: boolean;
}

// ---- 命令 ----

export const api = {
  bootstrap: () => invoke<Bootstrap>("bootstrap"),
  getLocalIp: () => invoke<string>("get_local_ip"),
  getPairingQr: () => invoke<PairingQr>("get_pairing_qr"),
  refreshPairingCode: () => invoke<string>("refresh_pairing_code"),
  checkEnvironment: () => invoke<Environment>("check_environment"),
  autoInstallBundledEnvironment: () =>
    invoke<AutoEnvironmentResult>("auto_install_bundled_environment"),
  openDownload: (target: "obs" | "vbcable") =>
    invoke<void>("open_download", { target }),
  listPhones: () => invoke<DiscoveredPhone[]>("list_phones"),
  getSession: () => invoke<SessionState>("get_session"),
  connectPhone: (deviceId: string) =>
    invoke<void>("connect_phone", { deviceId }),
  disconnect: () => invoke<void>("disconnect"),
  getStats: () => invoke<{ latencyMs: number; p95Ms: number }>("get_stats"),
  getAppSettings: () => invoke<AppSettings>("get_app_settings"),
  setAppSettings: (settings: Partial<AppSettings>) =>
    invoke<AppSettings>("set_app_settings", { settings }),
  resolveClose: (choice: "tray" | "quit", remember: boolean) =>
    invoke<void>("resolve_close", { choice, remember }),
};

// ---- 事件 ----

type AppEvent =
  | { event: "phones_updated"; phones: DiscoveredPhone[] }
  | { event: "session_changed"; state: SessionState }
  | { event: "pairing_code_changed"; code: string }
  | ({ event: "stats" } & Stats)
  | { event: "log"; level: string; message: string }
  | {
      event: "environment_checked";
      obs_camera: boolean;
      virtual_audio_in: boolean;
      virtual_audio_out: boolean;
    };

export const events = {
  onPhones: (cb: (phones: DiscoveredPhone[]) => void): Promise<UnlistenFn> =>
    listen<Extract<AppEvent, { event: "phones_updated" }>>(
      "linkcast://phones-updated",
      (e) => cb(e.payload.phones),
    ),

  onSession: (cb: (s: SessionState) => void): Promise<UnlistenFn> =>
    listen<Extract<AppEvent, { event: "session_changed" }>>(
      "linkcast://session-changed",
      (e) => cb(e.payload.state),
    ),

  onPairingCode: (cb: (code: string) => void): Promise<UnlistenFn> =>
    listen<Extract<AppEvent, { event: "pairing_code_changed" }>>(
      "linkcast://pairing-code-changed",
      (e) => cb(e.payload.code),
    ),

  onStats: (cb: (s: Stats) => void): Promise<UnlistenFn> =>
    listen<Extract<AppEvent, { event: "stats" }>>("linkcast://stats", (e) =>
      cb({
        latency_ms: e.payload.latency_ms,
        p95_ms: e.payload.p95_ms,
        fps: e.payload.fps,
        bitrate: e.payload.bitrate,
        dropped_frames: e.payload.dropped_frames,
      }),
    ),

  onLog: (
    cb: (level: string, message: string) => void,
  ): Promise<UnlistenFn> =>
    listen<Extract<AppEvent, { event: "log" }>>("linkcast://log", (e) =>
      cb(e.payload.level, e.payload.message),
    ),

  onPipelineStats: (
    cb: (s: PipelineStats) => void,
  ): Promise<UnlistenFn> =>
    listen<PipelineStats>("linkcast://pipeline-stats", (e) => cb(e.payload)),

  /** 关闭窗口且设置为「每次询问」时触发 */
  onCloseRequested: (cb: () => void): Promise<UnlistenFn> =>
    listen("linkcast://close-requested", () => cb()),
};
