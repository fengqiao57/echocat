<script lang="ts">
  /**
   * 移动端主界面（Android）
   *
   * 与桌面端的根本差异：
   * - 手机是「采集方」：用户在这里选择要分享什么
   * - 屏幕窄：单列布局，大按钮，触控优先
   * - 电池与发热敏感：状态要克制，避免高频重绘
   * - 连接流程短：扫码或输配对码 → 直接开会话
   *
   * 设计取向：一屏之内完成「扫描 → 连接 → 开播」，不设多级菜单。
   */
  import { onMount } from "svelte";
  import { invoke } from "@tauri-apps/api/core";

  interface PhoneInfo {
    name: string;
    model: string;
    androidVersion: string;
    thermalLevel: number;
    wifiBand: string;
  }

  interface SessionInfo {
    state: "idle" | "connecting" | "streaming" | "disconnected";
    peer: string | null;
    reason: string | null;
  }

  interface StreamStats {
    videoFrames: number;
    audioFrames: number;
    bytes: number;
    latencyMs: number;
    fps: number;
    bitrateKbps: number;
  }

  interface FeatureToggles {
    camera: boolean;
    microphone: boolean;
    speaker: boolean;
  }

  interface CameraState {
    facing: "front" | "back";
    front: boolean;
    hasFront: boolean;
    hasBack: boolean;
    canSwitch: boolean;
  }

  let phone: PhoneInfo | null = null;
  let session: SessionInfo = { state: "idle", peer: null, reason: null };
  let stats: StreamStats | null = null;
  let features: FeatureToggles = { camera: true, microphone: true, speaker: true };
  let cameraState: CameraState = {
    facing: "front",
    front: true,
    hasFront: true,
    hasBack: true,
    canSwitch: true,
  };
  let cameraBusy = false;
  let pairingCode = "";
  /** 电脑的局域网 IP。配对码本身不包含地址，需要单独填。 */
  let desktopHost = "";
  let busy = false;
  let errorMessage: string | null = null;
  let showCodeInput = false;
  /** 扬声器音路：true=通话音（占用通话音路），false=媒体音（可与其它 APP 同时播放） */
  let speakerVoiceMode = false;
  let modeBusy = false;
  let page: "home" | "settings" = "home";
  let batteryWhitelisted = false;
  let strongEchoGuard = true;
  const APP_VERSION = "0.1.5";
  // 开源版默认关闭在线更新；如需启用，可在构建前设置 VITE_UPDATE_API。
  const OFFICIAL_SITE =
    ((import.meta as any).env?.VITE_OFFICIAL_SITE as string | undefined) ||
    "https://github.com/fengqiao57/echocat";
  const RELEASES_URL =
    ((import.meta as any).env?.VITE_RELEASES_URL as string | undefined) ||
    "https://github.com/fengqiao57/echocat/releases";
  const UPDATE_API =
    ((import.meta as any).env?.VITE_UPDATE_API as string | undefined) ?? "";
  let updateInfo: { latest: string; url: string; notes: string } | null = null;
  let showUpdateModal = false;
  let checkingUpdate = false;
  let updateMessage: string | null = null;
  let updateMessageTimer: ReturnType<typeof setTimeout> | null = null;

  function flashUpdateMessage(text: string | null) {
    updateMessage = text;
    if (updateMessageTimer) clearTimeout(updateMessageTimer);
    updateMessageTimer = null;
    if (text) {
      updateMessageTimer = setTimeout(() => {
        updateMessage = null;
      }, 4000);
    }
  }

  function clientId(): string {
    try {
      let id = localStorage.getItem("echocat-client");
      if (!id) {
        id = crypto.randomUUID();
        localStorage.setItem("echocat-client", id);
      }
      return id;
    } catch {
      return "";
    }
  }

  /**
   * 检查更新。
   *
   * - 启动 / 进入设置页时静默检查：发现新版本只在版本行显示「发现新版本」，
   *   不打断用户；用户点击版本行再弹更新框。
   * - 用户手动点击版本号：有更新时直接弹更新框，已是最新/失败给一行文字反馈。
   * - 仅当构建时配置了 `VITE_UPDATE_API` 才会发起请求；开源版默认关闭，也不会上报统计。
   */
  async function checkUpdate(manual = false) {
    if (checkingUpdate) return;
    if (!UPDATE_API) {
      if (manual) flashUpdateMessage("开源版未配置更新服务");
      return;
    }
    if (manual) {
      checkingUpdate = true;
      flashUpdateMessage(null);
    }
    // 8 秒无响应就中止，避免手动检查时一直停在「检查中…」。
    const ctrl = new AbortController();
    const abortTimer = setTimeout(() => ctrl.abort(), 8000);
    try {
      const res = await fetch(
        `${UPDATE_API}?device=android&version=${APP_VERSION}&client=${clientId()}`,
        { cache: "no-store", signal: ctrl.signal },
      );
      if (!res.ok) {
        if (manual) flashUpdateMessage("检查更新失败，请稍后再试。");
        return;
      }
      const data = await res.json();
      if (data.updateAvailable) {
        updateInfo = {
          latest: data.latest,
          url: data.url,
          notes: data.notesText || data.notes || "",
        };
        if (manual) {
          flashUpdateMessage(null);
          showUpdateModal = true;
        }
      } else {
        updateInfo = null;
        if (manual) flashUpdateMessage(`当前已是最新版本 v${APP_VERSION}`);
      }
    } catch {
      /* 离线时静默；手动检查时给出提示 */
      if (manual) flashUpdateMessage("网络不可用，无法检查更新。");
    } finally {
      clearTimeout(abortTimer);
      if (manual) checkingUpdate = false;
    }
  }

  /** 点击「版本」行：已有新版本就弹更新框；否则执行一次手动检查。 */
  function onVersionClick() {
    if (updateInfo) {
      updateMessage = null;
      showUpdateModal = true;
      return;
    }
    void checkUpdate(true);
  }

  async function openUpdate() {
    if (!updateInfo) return;
    await openExternal(updateInfo.url);
    // 用户可能只是去下载页看看，尚未真正更新；保留「发现新版本」标记。
    showUpdateModal = false;
  }

  onMount(() => {
    loadPhoneInfo();
    void checkUpdate();
    loadSpeakerMode();
    loadSettingsStatus();
    syncSession();
    void loadCameraState();
    const timer = setInterval(async () => {
      await syncSession();
      await loadCameraState();
      if (session.state === "streaming") await refreshStats();
    }, 600);
    return () => clearInterval(timer);
  });

  async function loadCameraState() {
    try {
      cameraState = await invoke<CameraState>("get_camera_state");
    } catch {
      /* 预览环境不可用 */
    }
  }

  async function switchCamera() {
    if (cameraBusy) return;
    cameraBusy = true;
    try {
      cameraState = await invoke<CameraState>("switch_camera");
      errorMessage = null;
    } catch (e) {
      errorMessage = String(e);
    } finally {
      cameraBusy = false;
    }
  }

  async function loadSettingsStatus() {
    try {
      batteryWhitelisted = await invoke<boolean>("get_battery_opt_status");
    } catch {
      /* 预览环境不可用 */
    }
    try {
      strongEchoGuard = await invoke<boolean>("get_strong_echo_guard");
    } catch {
      /* 默认开 */
    }
  }

  async function openAppSettingsPage() {
    try {
      await invoke("open_app_settings");
    } catch (e) {
      errorMessage = String(e);
    }
  }

  async function openExternal(url: string) {
    try {
      const target = url.startsWith("/") ? new URL(url, OFFICIAL_SITE).href : url;
      await invoke("open_external", { url: target });
    } catch (e) {
      errorMessage = String(e);
    }
  }

  async function toggleStrongEcho() {
    const next = !strongEchoGuard;
    strongEchoGuard = next;
    try {
      await invoke("set_strong_echo_guard", { enabled: next });
    } catch (e) {
      strongEchoGuard = !next;
      errorMessage = String(e);
    }
  }

  async function togglePage() {
    page = page === "settings" ? "home" : "settings";
    if (page === "settings") {
      await loadSettingsStatus();
      // 每次进入设置页也静默检查一次（可能距启动已过很久）
      void checkUpdate();
    }
  }

  async function loadSpeakerMode() {
    try {
      speakerVoiceMode = await invoke<boolean>("get_speaker_mode");
    } catch {
      /* 预览环境不可用 */
    }
  }

  async function setSpeakerMode(voice: boolean) {
    if (modeBusy || speakerVoiceMode === voice) return;
    modeBusy = true;
    const prev = speakerVoiceMode;
    speakerVoiceMode = voice;
    try {
      await invoke("set_speaker_mode", { voice });
    } catch (e) {
      speakerVoiceMode = prev;
      errorMessage = String(e);
    } finally {
      modeBusy = false;
    }
  }

  /**
   * 把界面状态对齐到后端真实推流状态。
   *
   * # 为什么必须轮询
   *
   * 连接不只由本页面发起：电脑端点击手机卡片后，手机弹出确认框，
   * 用户点「允许」后由 Rust 的 reverse 线程直接启动采集推流。
   * 这条路径不经过 connectByCode，所以页面不会自动知道已经连上；
   * 反过来电脑端断开时，也只有在下次刷新时才能发现。
   *
   * 这里每 600ms 问一次后端（开销可忽略），把「谁发起的连接」
   * 从界面逻辑里彻底解耦：界面上永远显示真实状态。
   */
  async function syncSession() {
    try {
      const info = await invoke<{ streaming: boolean; peer: string | null }>(
        "get_mobile_session",
      );
      if (info.streaming) {
        if (session.state !== "streaming") {
          session = { state: "streaming", peer: info.peer ?? null, reason: null };
          errorMessage = null;
        } else if (info.peer && info.peer !== session.peer) {
          session = { ...session, peer: info.peer };
        }
      } else if (session.state === "streaming") {
        // 后端已停止（电脑端断开、或采集被系统回收）
        session = { state: "disconnected", peer: null, reason: "电脑端已断开连接" };
        stats = null;
      }
    } catch {
      /* 预览环境或命令暂不可用：保持现有状态 */
    }
  }

  async function loadPhoneInfo() {
    try {
      phone = await invoke<PhoneInfo>("get_phone_info");
    } catch {
      // 预览模式（非 Tauri 环境）用占位数据
      phone = {
        name: "我的手机",
        model: "Android 设备",
        androidVersion: "13",
        thermalLevel: 0,
        wifiBand: "5GHz",
      };
    }
  }

  async function refreshStats() {
    try {
      const s = await invoke<StreamStats>("get_mobile_stats");
      // Rust 侧返回 snake_case，这里做一次兼容映射，避免界面出现 undefined
      stats = {
        videoFrames: s?.videoFrames ?? (s as any)?.video_frames ?? 0,
        audioFrames: s?.audioFrames ?? (s as any)?.audio_frames ?? 0,
        bytes: s?.bytes ?? 0,
        latencyMs: s?.latencyMs ?? (s as any)?.latency_ms ?? 0,
        fps: s?.fps ?? 0,
        bitrateKbps: s?.bitrateKbps ?? (s as any)?.bitrate_kbps ?? 0,
      };
    } catch {
      /* 统计失败不影响推流 */
    }
  }

  /**
   * 把焦点移到配对码输入框，并收起当前键盘。
   *
   * 为什么需要显式做这件事：
   * 两个输入框紧挨着，键盘弹出后布局会重排。用户在 IP 框里点
   * 「下一项」时，WebView 的点击坐标可能落在重排前的旧位置上，
   * 表现为「点了第二个框但焦点没动」。由我们主动转移焦点可以绕开。
   */
  function focusCodeInput() {
    const el = document.getElementById("lc-code") as HTMLInputElement | null;
    if (!el) return;
    (document.activeElement as HTMLElement | null)?.blur();
    setTimeout(() => {
      el.focus();
      // 已填过就把光标放末尾，别全选覆盖
      const len = el.value.length;
      try {
        el.setSelectionRange(len, len);
      } catch {
        /* 部分 WebView 不支持 */
      }
    }, 30);
  }

  /** IP 框的按键处理：任何「确认类」按键都跳到配对码。 */
  function focusCodeOnEnter(e: KeyboardEvent) {
    if (e.key === "Enter" || e.keyCode === 13 || e.key === "Next") {
      e.preventDefault();
      focusCodeInput();
    }
  }

  /** IP 框失焦时，若 IP 已填好且配对码为空，自动把焦点送到配对码。 */
  function onHostBlur() {
    if (desktopHost.trim() && pairingCode.length === 0) {
      // 延迟一点，避开「用户其实是想点别的地方」的情况
      setTimeout(() => {
        if (document.activeElement === document.body) focusCodeInput();
      }, 60);
    }
  }

  async function connectByCode() {
    if (pairingCode.length !== 6) {
      errorMessage = "请输入 6 位配对码";
      return;
    }
    if (!desktopHost.trim()) {
      errorMessage = "请填写电脑的 IP 地址（电脑端界面底部会显示）";
      return;
    }
    busy = true;
    errorMessage = null;
    session = { state: "connecting", peer: null, reason: null };

    try {
      // 约定格式：code@host，由 Rust 侧拆分
      await invoke("connect_desktop", {
        code: `${pairingCode}@${desktopHost.trim()}`,
      });
      session = { state: "streaming", peer: desktopHost.trim(), reason: null };
    } catch (e) {
      session = { state: "disconnected", peer: null, reason: String(e) };
      errorMessage = String(e);
    } finally {
      busy = false;
    }
  }

  /**
   * 扫码并连接。
   *
   * # 流程
   *
   * 点按钮 → 打开全屏扫码界面（CameraX 预览 + ML Kit 识别）
   *        → 对准电脑上的二维码，自动识别
   *        → 自动解析出 IP 与配对码
   *        → 自动连接
   *
   * 用户全程只需要「对准」，不用复制粘贴、也不用打字。
   *
   * # 解析规则（与 Rust 侧 parse_qr_payload 一致）
   *
   * - `linkcast://connect?host=192.168.1.105&code=123456`
   * - `123456@192.168.1.105`
   * - `123456`（纯配对码，需 IP 已填）
   */
  async function openScanner() {
    if (busy) return;
    busy = true;
    errorMessage = null;

    try {
      const raw = await invoke<string>("scan_qr_code");
      const t = (raw ?? "").trim();
      if (!t) {
        throw new Error("没有扫到内容");
      }

      let host: string | null = null;
      let code: string | null = null;

      if (t.startsWith("linkcast://")) {
        const q = t.includes("?") ? t.split("?")[1] : t;
        for (const pair of q.split("&")) {
          const [k, v] = pair.split("=");
          if (k === "host") host = v;
          if (k === "code") code = v;
        }
      } else if (t.includes("@")) {
        const [c, h] = t.split("@");
        if (/^\d{6}$/.test(c.trim())) {
          code = c.trim();
          host = h.trim();
        }
      } else if (/^\d{6}$/.test(t)) {
        code = t;
      }

      if (!code) {
        throw new Error("扫到的内容不是传声猫的配对码");
      }

      if (host) desktopHost = host;
      pairingCode = code;

      // 扫码成功就直接连接，不要展开手动输入区。
      //
      // 之前这里写了 showCodeInput = true，导致扫码完成后界面又弹出
      // 「请输入 6 位配对码」——用户会以为扫码没生效。
      // 扫码的语义就是「扫完即连」，中间不该出现任何输入界面。
      showCodeInput = false;

      // 没有 IPv4 就没法连，这时才需要用户介入
      if (!desktopHost.trim()) {
        showCodeInput = true;
        throw new Error("二维码里没有电脑 IP，请手动填写");
      }

      await connectByCode();
    } catch (e) {
      const msg = String(e);
      // 用户主动取消不算错误
      errorMessage = msg.includes("取消") ? null : `扫码失败：${msg}`;
    } finally {
      busy = false;
    }
  }

  async function disconnect() {
    busy = true;
    try {
      await invoke("disconnect_desktop");
    } catch {
      /* 断开失败也要复位 UI */
    }
    session = { state: "idle", peer: null, reason: null };
    stats = null;
    busy = false;
  }

  async function toggleFeature(key: keyof FeatureToggles) {
    features[key] = !features[key];
    features = features;
    try {
      await invoke("set_features", { features });
    } catch (e) {
      errorMessage = String(e);
    }
  }

  function formatBitrate(kbps: number): string {
    if (kbps >= 1000) return `${(kbps / 1000).toFixed(1)} Mbps`;
    return `${kbps} kbps`;
  }

  $: thermalWarning =
    phone && phone.thermalLevel >= 2
      ? `手机温度偏高，画面会自动降到 ${phone.thermalLevel >= 3 ? "360p" : "720p"}`
      : null;

  // 功能开关定义放在 script 里：Svelte 模板内联对象不支持 TS 的 `as const`
  type FeatureKey = "camera" | "microphone" | "speaker";
  const featureItems: Array<{
    key: FeatureKey;
    label: string;
    desc: string;
    icon: "camera" | "mic" | "speaker";
  }> = [
    { key: "camera", label: "摄像头", desc: "把画面传给电脑", icon: "camera" },
    { key: "microphone", label: "麦克风", desc: "把声音传给电脑", icon: "mic" },
    { key: "speaker", label: "扬声器", desc: "听电脑播放的声音", icon: "speaker" },
  ];
</script>

<!-- 移动端样式：触控优先，大点击区域，安全区适配 -->
<style>
  .mobile-shell {
    height: 100dvh;
    overflow: hidden;
    display: flex;
    flex-direction: column;
    background: #f7f8fa;
    /* 刘海屏安全区 */
    padding-top: env(safe-area-inset-top);
    padding-bottom: env(safe-area-inset-bottom);
  }

  /* 页面主体独立滚动：顶栏永远固定，不随内容滚走 */
  .mobile-main {
    flex: 1 1 auto;
    min-height: 0;
    overflow-y: auto;
    -webkit-overflow-scrolling: touch;
    overscroll-behavior: contain;
  }

  .tap {
    min-height: 52px;
    -webkit-tap-highlight-color: transparent;
    touch-action: manipulation;
  }

  /* 顶栏按钮：覆盖 .tap 的 52px 最小高度，与 36px 的猫头/齿轮对齐 */
  .tap-topbar {
    min-height: 36px;
    height: 36px;
  }

  /* 设置页右侧的小控件：统一 30px 高、胶囊圆角，不再被 .tap 撑到 52px */
  .mini-btn,
  .mini-badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 4px;
    flex-shrink: 0;
    height: 30px;
    padding: 0 11px;
    border-radius: 9999px;
    font-size: 11px;
    font-weight: 500;
    line-height: 1;
    white-space: nowrap;
    -webkit-tap-highlight-color: transparent;
  }

  .mini-btn {
    transition: transform 120ms ease, background-color 120ms ease;
    touch-action: manipulation;
  }

  .mini-btn:active {
    transform: scale(0.95);
  }
</style>

<div class="mobile-shell">
  {#if showUpdateModal && updateInfo}
    <div class="fixed inset-0 z-[60] flex items-center justify-center bg-ink-900/40 p-6 backdrop-blur-sm">
      <div class="w-full max-w-sm rounded-3xl border border-ink-200/70 bg-white p-6 shadow-lift">
        <div class="flex items-start gap-3">
          <div class="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-brand-50 text-brand-600">
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3v12m0 0-4-4m4 4 4-4M4 21h16"/></svg>
          </div>
          <div class="min-w-0">
            <h2 class="text-[15px] font-semibold text-ink-900">发现新版本 v{updateInfo.latest}</h2>
            <p class="mt-1 whitespace-pre-line text-[11.5px] leading-relaxed text-ink-500">{updateInfo.notes || "建议更新到最新版本。"}</p>
          </div>
        </div>
        <div class="mt-5 flex justify-end gap-2">
          <button class="rounded-xl border border-ink-200 px-3 py-2 text-[12px] font-medium text-ink-600 active:scale-95" on:click={() => (showUpdateModal = false)}>稍后</button>
          <button class="rounded-xl bg-brand-600 px-3 py-2 text-[12px] font-medium text-white active:scale-95" on:click={openUpdate}>去下载</button>
        </div>
      </div>
    </div>
  {/if}


  <!-- 顶栏 -->
  <header class="flex shrink-0 items-center justify-between bg-[#f7f8fa] px-5 pb-2 pt-4">
    <div class="flex items-center gap-2.5">
      <div
        class="relative flex h-9 w-9 shrink-0 items-center justify-center overflow-hidden rounded-xl border border-ink-200/70 bg-white shadow-soft"
      >
        <img src="/logo.png" alt="" class="h-full w-full object-contain p-0.5" />
      </div>
      <div>
        <div class="text-[15px] font-semibold leading-tight text-ink-900">传声猫</div>
        <div class="text-[10px] text-ink-400">
          {phone ? `${phone.model} · ${phone.wifiBand}` : "正在读取设备…"}
        </div>
      </div>
    </div>

    <div class="flex items-center gap-2">
      {#if session.state === "streaming"}
        <button
          class="tap tap-topbar rounded-xl bg-white px-3 text-[12px] font-medium text-danger shadow-soft"
          on:click={disconnect}
          disabled={busy}
        >
          断开
        </button>
      {/if}
      <button
        class="tap tap-topbar flex w-9 items-center justify-center rounded-xl bg-white text-ink-500 shadow-soft"
        aria-label="设置"
        on:click={togglePage}
      >
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round">
          <path d="M9.594 3.94c.09-.542.56-.94 1.11-.94h2.593c.55 0 1.02.398 1.11.94l.213 1.281c.063.374.313.686.645.87.074.04.147.083.22.127.324.196.72.257 1.075.124l1.217-.456a1.125 1.125 0 011.37.49l1.296 2.247a1.125 1.125 0 01-.26 1.431l-1.003.827c-.293.24-.438.613-.431.992a6.759 6.759 0 010 .255c-.007.378.138.75.43.99l1.005.828c.424.35.534.954.26 1.43l-1.298 2.247a1.125 1.125 0 01-1.369.491l-1.217-.456c-.355-.133-.75-.072-1.076.124a6.57 6.57 0 01-.22.128c-.331.183-.581.495-.644.869l-.213 1.28c-.09.543-.56.941-1.11.941h-2.594c-.55 0-1.02-.398-1.11-.94l-.213-1.281c-.062-.374-.312-.686-.644-.87a6.52 6.52 0 01-.22-.127c-.325-.196-.72-.257-1.076-.124l-1.217.456a1.125 1.125 0 01-1.369-.49l-1.297-2.247a1.125 1.125 0 01.26-1.431l1.004-.827c.292-.24.437-.613.43-.992a6.932 6.932 0 010-.255c.007-.378-.138-.75-.43-.99l-1.004-.828a1.125 1.125 0 01-.26-1.43l1.297-2.247a1.125 1.125 0 011.37-.491l1.216.456c.356.133.751.072 1.076-.124.072-.044.146-.087.22-.128.332-.183.582-.495.644-.869l.214-1.28z" />
          <path d="M15 12a3 3 0 11-6 0 3 3 0 016 0z" />
        </svg>
      </button>
    </div>
  </header>

  <main class="mobile-main flex-1 space-y-3 px-4 pb-6">
    {#if page === "home"}
    <!-- 温度提示 -->
    {#if thermalWarning}
      <div class="rounded-2xl border border-warn/30 bg-warn/5 px-4 py-3">
        <p class="text-[12px] leading-relaxed text-ink-600">{thermalWarning}</p>
      </div>
    {/if}

    <!-- 错误提示 -->
    {#if errorMessage}
      <div class="rounded-2xl border border-danger/30 bg-danger/5 px-4 py-3">
        <p class="selectable text-[12px] leading-relaxed text-danger">{errorMessage}</p>
      </div>
    {/if}

    <!-- 主状态卡 -->
    <section class="rounded-3xl border border-ink-200/70 bg-white p-5 shadow-soft">
      {#if session.state === "idle"}
        <div class="text-center">
          <div
            class="mx-auto flex h-16 w-16 items-center justify-center rounded-2xl bg-ink-50 text-ink-300"
          >
            <svg width="30" height="30" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round">
              <rect x="9" y="2" width="6" height="20" rx="2" />
              <path d="M12 18h.01" />
            </svg>
          </div>
          <h2 class="mt-4 text-[16px] font-semibold text-ink-900">连接到电脑</h2>
          <p class="mt-1.5 text-[12px] leading-relaxed text-ink-400">
            扫描电脑上显示的二维码<br />或手动输入 6 位配对码
          </p>

          <button
            class="tap mt-5 w-full rounded-2xl bg-brand-600 text-[15px] font-medium text-white shadow-soft active:scale-[0.98] disabled:opacity-50"
            on:click={openScanner}
            disabled={busy}
          >
            扫描二维码
          </button>



          <button
            class="tap mt-2.5 w-full rounded-2xl border border-ink-200 bg-white text-[14px] font-medium text-ink-700 active:scale-[0.98]"
            on:click={() => (showCodeInput = !showCodeInput)}
          >
            手动输入配对码
          </button>
        </div>

        {#if showCodeInput}
          <div class="mt-4 border-t border-ink-100 pt-4">
            <!-- 电脑 IP。配对码不含地址信息，必须单独填写。 -->
            <label class="mb-1.5 block px-1 text-[11px] font-medium text-ink-500" for="lc-host">
              电脑 IP 地址
            </label>
            <input
              id="lc-host"
              class="w-full rounded-2xl border border-ink-200 bg-ink-50/50 px-4 py-3 font-mono text-base text-ink-900 outline-none focus:border-brand-400"
              type="text"
              inputmode="decimal"
              autocomplete="off"
              enterkeyhint="next"
              placeholder="192.168.1.105"
              bind:value={desktopHost}
              on:input={() => {
                // 只保留 IP 允许的字符，避免「IP 里混进配对码」。
                // 用户手动从电脑复制粘贴时可能带空格或 http:// 前缀。
                desktopHost = desktopHost
                  .replace(/^https?:\/\//i, "")
                  .replace(/\s/g, "")
                  .replace(/[^0-9.]/g, "");
              }}
              on:keydown={focusCodeOnEnter}
              on:keyup={focusCodeOnEnter}
              on:blur={onHostBlur}
            />
            <!--
              「下一步」按钮。

              为什么需要它：
              Android WebView 里软键盘的「下一项」在 MIUI 上常常不触发 keydown，
              enterkeyhint="next" 也不一定生效（真机实测：按了没反应）。
              所以这里放一个显式按钮，不依赖任何键盘事件。

              IP 已经有效时才显示，避免干扰输入。
            -->
            {#if desktopHost.trim().split(".").length === 4}
              <button
                class="tap mt-2 w-full rounded-xl bg-ink-100 py-2.5 text-[12px] font-medium text-ink-600 active:scale-[0.98]"
                on:click={focusCodeInput}
              >
                下一步：填写配对码 →
              </button>
            {/if}
            <p class="mt-1 px-1 text-[10px] text-ink-400">
              电脑端传声猫界面右下角「本机地址」显示的就是这个
            </p>

            <label class="mb-1.5 mt-3 block px-1 text-[11px] font-medium text-ink-500" for="lc-code">
              配对码
            </label>
            <input
              id="lc-code"
              class="w-full rounded-2xl border border-ink-200 bg-ink-50/50 px-4 py-3.5 text-center font-mono text-2xl tracking-[0.4em] text-ink-900 outline-none focus:border-brand-400"
              type="tel"
              inputmode="numeric"
              autocomplete="off"
              enterkeyhint="go"
              maxlength="6"
              placeholder="000000"
              bind:value={pairingCode}
              on:input={(e) => {
                const el = e.currentTarget;
                const digits = el.value.replace(/\D/g, "").slice(0, 6);
                pairingCode = digits;

                // 填满 6 位就自动连接。
                //
                // 踩过的坑：原来在这里直接 `el.blur(); connectByCode();`，
                // 但 Android WebView 里 blur 会同步触发重渲染，
                // 有时把值回滚成上一次的（bind:value 与手写 on:input 竞争），
                // 结果 connectByCode 拿到的是 5 位——连接根本没发出。
                //
                // 现在把动作放到下一轮事件循环，等 DOM 稳定后再执行，
                // 并且用局部变量 digits 判断，不读响应式值。
                if (digits.length === 6 && desktopHost.trim() && !busy) {
                  setTimeout(() => {
                    if (!busy) {
                      el.blur();
                      connectByCode();
                    }
                  }, 80);
                }
              }}
              on:keydown={(e) => {
                if ((e.key === "Enter" || e.keyCode === 13) &&
                    pairingCode.length === 6 && desktopHost.trim() && !busy) {
                  e.preventDefault();
                  if (e.currentTarget instanceof HTMLElement) {
                    e.currentTarget.blur();
                  }
                  connectByCode();
                }
              }}
            />
            <button
              class="tap mt-2.5 w-full rounded-2xl bg-brand-600 text-[15px] font-medium text-white shadow-soft active:scale-[0.98] disabled:opacity-40"
              on:click={connectByCode}
              disabled={busy || pairingCode.length !== 6 || !desktopHost.trim()}
            >
              {busy ? "连接中…" : "连接"}
            </button>
          </div>
        {/if}
      {:else if session.state === "connecting"}
        <div class="flex flex-col items-center py-6">
          <span
            class="h-8 w-8 animate-spin rounded-full border-[3px] border-brand-200 border-t-brand-600"
          ></span>
          <p class="mt-4 text-[14px] font-medium text-ink-700">正在连接电脑…</p>
          <p class="mt-1 text-[11px] text-ink-400">请在电脑上确认配对</p>
        </div>
      {:else if session.state === "streaming"}
        <div>
          <div class="flex items-center justify-between">
            <div class="flex items-center gap-2">
              <span class="relative flex h-2.5 w-2.5">
                <span
                  class="absolute inline-flex h-full w-full animate-pulse-ring rounded-full bg-ok"
                ></span>
                <span class="relative inline-flex h-2.5 w-2.5 rounded-full bg-ok"></span>
              </span>
              <span class="text-[14px] font-semibold text-brand-900">正在推流</span>
            </div>
            {#if session.peer}
              <span class="text-[11px] text-ink-400">{session.peer}</span>
            {/if}
          </div>

          <!-- 实时统计：延迟 + 帧率 / 码率 -->
          {#if stats}
            <div class="mt-4 space-y-2">
              <div class="rounded-2xl bg-ink-50 px-3 py-2.5">
                <div class="text-[10px] text-ink-400">延迟</div>
                <div class="mt-0.5 font-mono text-lg font-semibold text-ink-900">
                  {stats.latencyMs}
                  <span class="text-[11px] font-normal text-ink-400">ms</span>
                </div>
              </div>
              <div class="grid grid-cols-2 gap-2">
                <div class="rounded-2xl bg-ink-50 px-3 py-2.5">
                  <div class="text-[10px] text-ink-400">帧率</div>
                  <div class="mt-0.5 font-mono text-lg font-semibold text-ink-900">
                    {stats.fps}
                    <span class="text-[11px] font-normal text-ink-400">fps</span>
                  </div>
                </div>
                <div class="rounded-2xl bg-ink-50 px-3 py-2.5">
                  <div class="text-[10px] text-ink-400">码率</div>
                  <div class="mt-0.5 font-mono text-lg font-semibold text-ink-900">
                    {formatBitrate(stats.bitrateKbps)}
                  </div>
                </div>
              </div>
            </div>
          {/if}
        </div>
      {:else if session.state === "disconnected"}
        <div class="py-4 text-center">
          <p class="text-[14px] font-medium text-ink-700">连接已断开</p>
          {#if session.reason}
            <p class="mt-1 selectable text-[11px] text-ink-400">{session.reason}</p>
          {/if}
          <button
            class="tap mt-4 w-full rounded-2xl bg-brand-600 text-[14px] font-medium text-white active:scale-[0.98]"
            on:click={() => {
              session = { state: "idle", peer: null, reason: null };
              errorMessage = null;
            }}
          >
            重新连接
          </button>
        </div>
      {/if}
    </section>

    <!-- 功能开关（只在推流时可用） -->
    <section class="rounded-3xl border border-ink-200/70 bg-white p-4 shadow-soft">
      <h3 class="px-1 text-[13px] font-semibold text-ink-900">分享内容</h3>

      <div class="mt-2.5 space-y-1">
        {#each featureItems as item (item.key)}
          <button
            class="tap flex w-full items-center gap-3 rounded-2xl px-2 py-2.5 text-left active:bg-ink-50"
            on:click={() => toggleFeature(item.key)}
            disabled={session.state !== "streaming"}
          >
            <div
              class="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl {features[
                item.key
              ]
                ? 'bg-brand-50 text-brand-600'
                : 'bg-ink-100 text-ink-400'}"
            >
              {#if item.icon === "camera"}
                <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round">
                  <path d="M15.75 10.5l4.72-4.72a.75.75 0 011.28.53v11.38a.75.75 0 01-1.28.53l-4.72-4.72M4.5 18.75h9a2.25 2.25 0 002.25-2.25v-9a2.25 2.25 0 00-2.25-2.25h-9A2.25 2.25 0 002.25 7.5v9a2.25 2.25 0 002.25 2.25z" />
                </svg>
              {:else if item.icon === "mic"}
                <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round">
                  <path d="M12 18.75a6 6 0 006-6v-1.5m-6 7.5a6 6 0 01-6-6v-1.5m6 7.5v3.75m-3.75 0h7.5M12 15.75a3 3 0 01-3-3V4.5a3 3 0 116 0v8.25a3 3 0 01-3 3z" />
                </svg>
              {:else}
                <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round">
                  <path d="M19.114 5.636a9 9 0 010 12.728M16.463 8.288a5.25 5.25 0 010 7.424M6.75 8.25l4.72-4.72a.75.75 0 011.28.53v15.88a.75.75 0 01-1.28.53l-4.72-4.72H4.51c-.88 0-1.704-.507-1.938-1.354A9.01 9.01 0 012.25 12c0-.83.112-1.633.322-2.396C2.806 8.756 3.63 8.25 4.51 8.25H6.75z" />
                </svg>
              {/if}
            </div>

            <div class="min-w-0 flex-1">
              <div class="text-[13px] font-medium text-ink-800">{item.label}</div>
              <div class="text-[10px] text-ink-400">{item.desc}</div>
            </div>

            <!-- 开关 -->
            <div
              class="relative h-6 w-10 shrink-0 rounded-full transition-colors duration-200 {features[
                item.key
              ]
                ? 'bg-brand-600'
                : 'bg-ink-200'}"
            >
              <span
                class="absolute top-0.5 h-5 w-5 rounded-full bg-white shadow transition-transform duration-200 {features[
                  item.key
                ]
                  ? 'translate-x-[18px]'
                  : 'translate-x-0.5'}"
              ></span>
            </div>
          </button>
        {/each}
      </div>

      <!-- 前后摄像头切换：未推流时改下次首选方向，推流中热切换 -->
      <div class="mt-2 border-t border-ink-100 pt-2">
        <button
          class="tap flex w-full items-center gap-3 rounded-2xl px-2 py-2.5 text-left active:bg-ink-50 disabled:opacity-50"
          on:click={switchCamera}
          disabled={cameraBusy || !cameraState.canSwitch}
        >
          <div class="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-brand-50 text-brand-600">
            <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M4 4v5h5M20 20v-5h-5" />
              <path d="M20.5 9A8.5 8.5 0 0 0 5.6 5.6L4 9M3.5 15a8.5 8.5 0 0 0 14.9 3.4L20 15" />
            </svg>
          </div>
          <div class="min-w-0 flex-1">
            <div class="text-[13px] font-medium text-ink-800">切换摄像头</div>
            <div class="text-[10px] text-ink-400">
              {#if !cameraState.canSwitch}
                当前设备只有一个可用摄像头
              {:else}
                当前：{cameraState.front ? "前置" : "后置"} · 推流中切换会短暂中断画面
              {/if}
            </div>
          </div>
          {#if cameraState.canSwitch}
            <span class="mini-badge bg-brand-50 text-brand-700">
              {cameraBusy ? "切换中…" : cameraState.front ? "切到后置" : "切到前置"}
            </span>
          {/if}
        </button>
      </div>

      {#if session.state !== "streaming"}
        <p class="mt-2 px-1 text-[10px] text-ink-400">以上摄像头 / 麦克风 / 扬声器开关：连接电脑后可切换</p>
      {/if}

      <!-- 扬声器音路：通话音（防回音）/ 媒体音（高音质） -->
      <div class="mt-3 border-t border-ink-100 pt-3">
        <div class="flex items-center justify-between gap-3 px-1">
          <div class="min-w-0">
            <div class="text-[12px] font-medium text-ink-800">扬声器音路</div>
            <div class="text-[10px] text-ink-400">媒体音可与其他声音同时播放</div>
          </div>
          <div class="flex shrink-0 rounded-xl bg-ink-100 p-0.5">
            <button
              class="rounded-[10px] px-2.5 py-1 text-[10.5px] font-medium transition-colors {speakerVoiceMode
                ? 'bg-white text-brand-700 shadow-sm'
                : 'text-ink-500'}"
              disabled={modeBusy}
              on:click={() => setSpeakerMode(true)}
            >
              通话音
            </button>
            <button
              class="rounded-[10px] px-2.5 py-1 text-[10.5px] font-medium transition-colors {!speakerVoiceMode
                ? 'bg-white text-brand-700 shadow-sm'
                : 'text-ink-500'}"
              disabled={modeBusy}
              on:click={() => setSpeakerMode(false)}
            >
              媒体音
            </button>
          </div>
        </div>
        <p class="mt-1.5 px-1 text-[9.5px] leading-relaxed text-ink-400">
          {#if speakerVoiceMode}
            当前：通话音路，可能占用通话音路并暂停其他音频；回声由软件强回声抑制兜底
          {:else}
            当前：媒体音路，可与其他 APP 同时播放；回声由强回声抑制与电脑端抵消处理
          {/if}
        </p>
      </div>
    </section>

    <!-- 使用提示 -->
    <section class="rounded-3xl border border-ink-200/70 bg-white p-4 shadow-soft">
      <h3 class="px-1 text-[13px] font-semibold text-ink-900">连接后电脑端操作</h3>
      <ol class="mt-2.5 space-y-2">
        {#each ["电脑上打开微信 / 腾讯会议 / Zoom", "摄像头选「OBS Virtual Camera」", "麦克风选「CABLE Output」"] as step, i}
          <li class="flex gap-2.5 px-1">
            <span
              class="flex h-5 w-5 shrink-0 items-center justify-center rounded-md bg-brand-50 text-[10px] font-semibold text-brand-700"
            >
              {i + 1}
            </span>
            <span class="text-[11px] leading-5 text-ink-600">{step}</span>
          </li>
        {/each}
      </ol>
    </section>

    <!-- 设备信息 -->
    {#if phone}
      <section class="px-2 pb-2 text-center">
        <p class="text-[10px] text-ink-300">
          {phone.name} · Android {phone.androidVersion} · {phone.wifiBand}
        </p>
      </section>
    {/if}
    {:else}
    <!-- 设置页 -->
    <div class="flex items-center gap-2 px-1">
      <button
        type="button"
        class="flex items-center gap-1 rounded-full bg-white px-3 py-1.5 text-[12px] font-medium text-ink-600 shadow-soft active:scale-95"
        on:click={() => (page = "home")}
      >
        <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M15 6l-6 6 6 6" /></svg>
        返回
      </button>
      <h2 class="text-[14px] font-semibold text-ink-900">设置</h2>
    </div>

    <!-- 保活设置 -->
    <section class="rounded-3xl border border-ink-200/70 bg-white p-4 shadow-soft">
      <div class="flex items-center justify-between px-1">
        <h3 class="text-[13px] font-semibold text-ink-900">APP 保活</h3>
        <span class="text-[10px] text-ink-400">息屏 / 后台继续传输</span>
      </div>
      <div class="mt-2 space-y-0.5">
        <div class="flex items-center gap-3 rounded-2xl px-2 py-2.5">
          <div class="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-brand-50 text-brand-600">
            <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M12 3l7 3v5.2c0 4.4-2.9 7.5-7 8.8-4.1-1.3-7-4.4-7-8.8V6l7-3z" />
              <path d="M9.2 12.1l1.9 1.9 3.7-3.8" />
            </svg>
          </div>
          <div class="min-w-0 flex-1">
            <div class="text-[12.5px] font-medium text-ink-800">前台服务保活</div>
            <div class="text-[10px] text-ink-400">推流时保持前台服务，息屏继续传输</div>
          </div>
          <span class="mini-badge bg-ok/10 text-ok">
            <span class="h-1.5 w-1.5 rounded-full bg-ok"></span>
            已启用
          </span>
        </div>

        <button
          type="button"
          class="flex w-full items-center gap-3 rounded-2xl px-2 py-2.5 text-left active:bg-ink-50"
          on:click={openAppSettingsPage}
        >
          <div class="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl {batteryWhitelisted ? 'bg-brand-50 text-brand-600' : 'bg-ink-100 text-ink-400'}">
            <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <rect x="2.5" y="7.5" width="16" height="9" rx="2.2" />
              <path d="M21 10.5v3" />
              <path d="M6.2 10.5v3M9.6 10.5v3M13 10.5v3" />
            </svg>
          </div>
          <div class="min-w-0 flex-1">
            <div class="text-[12.5px] font-medium text-ink-800">电池优化白名单</div>
            <div class="text-[10px] text-ink-400">
              {batteryWhitelisted ? "已加入，系统不会轻易清理后台" : "未加入，锁屏久了可能被系统清理"}
            </div>
          </div>
          <span class="mini-btn {batteryWhitelisted ? 'bg-ok/10 text-ok' : 'bg-brand-50 text-brand-700'}">
            {batteryWhitelisted ? "已加入" : "去设置"}
          </span>
        </button>

        <button
          type="button"
          class="flex w-full items-center gap-3 rounded-2xl px-2 py-2.5 text-left active:bg-ink-50"
          on:click={toggleStrongEcho}
          aria-pressed={strongEchoGuard}
        >
          <div class="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl {strongEchoGuard ? 'bg-brand-50 text-brand-600' : 'bg-ink-100 text-ink-400'}">
            <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M4 10v4M8 7v10M12 4v16M16 8v8M20 10v4" />
              <path d="M4 4l16 16" />
            </svg>
          </div>
          <div class="min-w-0 flex-1">
            <div class="text-[12.5px] font-medium text-ink-800">强回声抑制</div>
            <div class="text-[10px] text-ink-400">外放有声时暂停上传麦克风，彻底消除回声</div>
          </div>
          <div class="relative h-6 w-10 shrink-0 rounded-full transition-colors {strongEchoGuard ? 'bg-brand-600' : 'bg-ink-200'}">
            <span class="absolute top-0.5 h-5 w-5 rounded-full bg-white shadow transition-transform {strongEchoGuard ? 'translate-x-[18px]' : 'translate-x-0.5'}"></span>
          </div>
        </button>
      </div>
      <p class="mt-2 px-1 text-[10px] leading-relaxed text-ink-400">
        若系统仍清理后台：在「电池优化白名单」里允许本应用，并在应用设置中开启自启动。
      </p>
    </section>

    <!-- APP 信息 -->
    <section class="rounded-3xl border border-ink-200/70 bg-white p-4 shadow-soft">
      <h3 class="px-1 text-[13px] font-semibold text-ink-900">APP 信息</h3>
      <div class="mt-2 space-y-0.5">
        <button
          type="button"
          class="flex w-full items-center gap-3 rounded-2xl px-2 py-2.5 text-left active:bg-ink-50"
          on:click={onVersionClick}
          disabled={checkingUpdate && !updateInfo}
        >
          <div class="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl {updateInfo ? 'bg-brand-50 text-brand-600' : 'bg-ink-100 text-ink-500'}">
            <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <circle cx="12" cy="12" r="9" />
              <path d="M12 11v5" />
              <path d="M12 7.6h.01" />
            </svg>
          </div>
          <div class="min-w-0 flex-1">
            <div class="text-[12.5px] font-medium text-ink-800">版本</div>
            <div class="text-[10px] text-ink-400">
              {#if updateInfo}
                发现新版本，点此查看更新说明
              {:else if checkingUpdate}
                正在检查更新…
              {:else}
                点击右侧版本号检查更新
              {/if}
            </div>
          </div>
          {#if updateInfo}
            <span class="mini-badge bg-brand-600 text-white shadow-sm">发现新版本 v{updateInfo.latest}</span>
          {:else}
            <span class="mini-badge bg-ink-100 font-mono text-ink-600">
              {checkingUpdate ? "检查中…" : `v${APP_VERSION}`}
              {#if !checkingUpdate}
                <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M20 11a8 8 0 10-2.3 5.7M20 4v7h-7" /></svg>
              {/if}
            </span>
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="shrink-0 text-ink-300" aria-hidden="true">
              <path d="M9 6l6 6-6 6" />
            </svg>
          {/if}
        </button>
        {#if updateMessage}
          <p class="px-2 pb-1 text-[10px] leading-relaxed {updateMessage.startsWith('当前已是最新') ? 'text-ok' : 'text-ink-500'}">
            {updateMessage}
          </p>
        {/if}

        <button
          type="button"
          class="flex w-full items-center gap-3 rounded-2xl px-2 py-2.5 text-left active:bg-ink-50"
          on:click={() => openExternal(RELEASES_URL)}
        >
          <div class="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-brand-50 text-brand-600">
            <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <rect x="2.5" y="4" width="19" height="12.5" rx="2" />
              <path d="M8.5 20h7M12 16.5V20" />
            </svg>
          </div>
          <div class="min-w-0 flex-1">
            <div class="text-[12.5px] font-medium text-ink-800">PC 端</div>
            <div class="text-[10px] text-ink-400">下载 Windows 客户端，与手机 APP 配合使用</div>
          </div>
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="shrink-0 text-ink-300" aria-hidden="true">
            <path d="M9 6l6 6-6 6" />
          </svg>
        </button>
      </div>
    </section>

    <!-- 关于 -->
    <section class="rounded-3xl border border-ink-200/70 bg-white p-4 shadow-soft">
      <h3 class="px-1 text-[13px] font-semibold text-ink-900">关于</h3>
      <p class="mt-2 px-1 text-[11.5px] leading-relaxed text-ink-500">
        传声猫 EchoCat 把手机变成电脑的摄像头、麦克风和扬声器，局域网直连、完全离线。
      </p>
      <div class="mt-2.5 rounded-2xl bg-brand-50/70 px-3 py-2.5 text-[10.5px] leading-relaxed text-ink-600">
        <span class="font-semibold text-brand-700">必须两端配合使用：</span>
        电脑需安装 Windows PC 端，手机需安装本 APP；两端连接同一个 Wi-Fi，或用数据线连接手机并开启「USB 网络共享」后，用电脑显示的二维码、配对码，或在电脑端点击「数据线连接的手机」连接，才能把手机的摄像头、麦克风和扬声器共享给电脑。
      </div>
      <p class="mt-2 px-1 text-[10.5px] leading-relaxed text-ink-400">
        免责声明：本软件按「现状」提供，不对使用造成的损失负责；请遵守当地法律法规，
        不要用于未经授权的录音、录像或监听。
      </p>
    </section>

    <!-- 官网菜单：与上方菜单行样式保持一致 -->
    <section class="rounded-3xl border border-ink-200/70 bg-white p-2 shadow-soft">
      <button
        type="button"
        class="flex w-full items-center gap-3 rounded-2xl px-2 py-2.5 text-left active:bg-ink-50"
        on:click={() => openExternal(OFFICIAL_SITE)}
      >
        <div class="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-brand-50 text-brand-600">
          <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <circle cx="12" cy="12" r="9" />
            <path d="M3 12h18M12 3c2.6 2.5 4 5.6 4 9s-1.4 6.5-4 9c-2.6-2.5-4-5.6-4-9s1.4-6.5 4-9z" />
          </svg>
        </div>
        <div class="min-w-0 flex-1">
          <div class="text-[12.5px] font-medium text-ink-800">项目主页</div>
          <div class="text-[10px] text-ink-400">打开 GitHub 项目主页，查看源码与使用说明</div>
        </div>
        <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="shrink-0 text-ink-300" aria-hidden="true">
          <path d="M9 6l6 6-6 6" />
        </svg>
      </button>
    </section>
    {/if}
  </main>
</div>
