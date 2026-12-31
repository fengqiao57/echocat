// 全局状态：Svelte store
// 单一数据源，组件只读，改动只通过 actions

import { writable, derived, get } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";
import type {
  Bootstrap,
  PipelineStats,
  DiscoveredPhone,
  Environment,
  PairingQr,
  SessionState,
  Stats,
} from "./api";
import { api, events } from "./api";

export interface LogEntry {
  id: number;
  level: string;
  message: string;
  time: string;
}

export const boot = writable<Bootstrap | null>(null);
export const phones = writable<DiscoveredPhone[]>([]);
export const session = writable<SessionState>({ state: "idle" });
export const pairingCode = writable<string>("");
export const pairingQr = writable<PairingQr | null>(null);
export const environment = writable<Environment | null>(null);
export const stats = writable<Stats | null>(null);
export const pipelineStats = writable<PipelineStats | null>(null);
export const logs = writable<LogEntry[]>([]);
export const loading = writable(true);
export const fatalError = writable<string | null>(null);

let logSeq = 0;

export function pushLog(level: string, message: string) {
  logs.update((l) => {
    const entry: LogEntry = {
      id: ++logSeq,
      level,
      message,
      time: new Date().toLocaleTimeString("zh-CN", { hour12: false }),
    };
    // 只保留最近 100 条
    const next = [entry, ...l];
    return next.slice(0, 100);
  });
}

/** 派生：是否正在传输 */
export const isStreaming = derived(
  session,
  ($s) => $s.state === "streaming",
);

/** 派生：是否忙碌（连接中/协商中/传输中） */
export const isBusy = derived(session, ($s) =>
  ["connecting", "negotiating", "streaming"].includes($s.state),
);

/** 派生：环境是否就绪 */
export const envReady = derived(
  environment,
  ($e) => !!$e && $e.obs_camera && $e.virtual_audio_in && $e.virtual_audio_out,
);

/** 初始化：拉全量状态 + 订阅事件 */
export async function init() {
  loading.set(true);
  fatalError.set(null);

  // 设计预览模式：没有 Tauri 运行时则用 mock 数据渲染，便于浏览器里走查 UI
  const mock = (window as any).__LINKCAST_MOCK__;
  if (!(window as any).__TAURI_INTERNALS__ && mock) {
    boot.set(mock.bootstrap);
    phones.set(mock.phones);
    session.set(mock.session);
    pairingCode.set(mock.bootstrap.pairingCode);
    pairingQr.set({
      uri: "linkcast://connect?host=192.168.1.10&port=47120&code=482913",
      svg: mock.pairingQrSvg ?? "",
      ip: "192.168.1.10",
      code: "482913",
    });
    environment.set({
      obs_camera: true,
      virtual_audio_in: true,
      virtual_audio_out: true,
      obs_path: null,
      problems: [],
    });
    stats.set({ latency_ms: 38, p95_ms: 52, fps: 30, bitrate: 4_000_000, dropped_frames: 2 });
    if (mock.pipelineStats) pipelineStats.set(mock.pipelineStats);
    pushLog("info", "传声猫 v0.1.0 已启动（设计预览模式）");
    pushLog("info", "环境检查通过，虚拟摄像头与声卡均可用");
    pushLog("warn", "当前为预览模式，不连接真实设备");
    loading.set(false);
    return;
  }

  try {
    const b = await api.bootstrap();
    boot.set(b);
    phones.set(b.phones);
    session.set(b.session);
    pairingCode.set(b.pairingCode);

    // 二维码可能因为无网络失败，不阻塞启动
    try {
      pairingQr.set(await api.getPairingQr());
    } catch (e) {
      pushLog("warn", `生成二维码失败: ${e}`);
    }

    // 环境检测比较慢（要查注册表），异步跑
    api
      .checkEnvironment()
      .then((env) => {
        environment.set(env);
        if (env.problems.length) {
          env.problems.forEach((p) => pushLog("warn", p));
        } else {
          pushLog("info", "环境检查通过，虚拟摄像头与声卡均可用");
        }
      })
      .catch((e) => pushLog("error", `环境检查失败: ${e}`));

    // 订阅
    await events.onPhones((p) => phones.set(p));
    await events.onSession((s) => session.set(s));
    await events.onPairingCode(async (code) => {
      pairingCode.set(code);
      try {
        pairingQr.set(await api.getPairingQr());
      } catch (e) {
        pushLog("warn", `刷新二维码失败: ${e}`);
      }
    });
    await events.onStats((s) => stats.set(s));
    await events.onLog((level, message) => pushLog(level, message));
    await events.onPipelineStats((s) => pipelineStats.set(s));

    pushLog("info", `传声猫 v${b.version} 已启动`);
  } catch (e) {
    fatalError.set(String(e));
    pushLog("error", `启动失败: ${e}`);
  } finally {
    loading.set(false);
  }

  // 渲染自检：延迟一拍等 DOM 稳定后上报实际渲染状态
  setTimeout(reportRenderProbe, 900);
}

/** 上报渲染状态，供无截图环境验证（Rust 侧仅在 LINKCAST_PROBE=1 时落盘） */
async function reportRenderProbe() {
  try {
    const app = document.getElementById("app");
    const text = (app?.innerText ?? "").trim();
    await invoke("report_probe", {
      payload: {
        title: document.title,
        app_children: app?.children.length ?? 0,
        text_length: text.length,
        text_preview: text.slice(0, 300),
        has_error: text.includes("启动失败"),
        rendered: (app?.children.length ?? 0) > 0 && text.length > 50,
      },
    });
  } catch {
    /* 自检失败不影响主流程 */
  }
}

/** 刷新配对码 */
export async function refreshCode() {
  try {
    const code = await api.refreshPairingCode();
    pairingCode.set(code);
    pairingQr.set(await api.getPairingQr());
    pushLog("info", "配对码已刷新");
  } catch (e) {
    pushLog("error", `刷新失败: ${e}`);
  }
}

/** 连接手机 */
export async function connect(deviceId: string) {
  // ============================================================
  // 先本地置为「连接中」，再发命令
  // ============================================================
  //
  // # 为什么不能只依赖后端推送
  //
  // `connect_phone` 是 spawn 一个后台任务后**立即返回**的，
  // 真正把状态切成 Connecting 是在那个任务里。两者之间
  // 有一次 IPC 往返 + 调度延迟，界面会出现「点了没反应」的一瞬。
  //
  // 先本地置位，用户点下去马上能看到「连接中」；
  // 后端后续推送的 Connecting / Streaming / Disconnected
  // 又会覆盖它，不会出现状态卡住。
  const target = get(phones).find((p) => p.device.id === deviceId);
  if (target) {
    session.set({ state: "connecting", phone_name: target.device.name });
  }

  try {
    await api.connectPhone(deviceId);
  } catch (e) {
    pushLog("error", `连接失败: ${e}`);
    // 连接没发出去，立刻回退到空闲，否则界面会一直转圈
    session.set({ state: "idle" });
  }
}

/** 断开 */
export async function disconnect() {
  try {
    await api.disconnect();
    stats.set(null);
  } catch (e) {
    pushLog("error", `断开失败: ${e}`);
  }
}

/** 打开下载页 */
export async function openDownload(target: "obs" | "vbcable") {
  try {
    await api.openDownload(target);
  } catch (e) {
    pushLog("error", `打开链接失败: ${e}`);
  }
}

/** 重新检测环境 */
export async function recheckEnvironment() {
  try {
    environment.set(await api.checkEnvironment());
    pushLog("info", "环境已重新检测");
  } catch (e) {
    pushLog("error", `检测失败: ${e}`);
  }
}
