<script lang="ts">
  import { onMount } from "svelte";
  import { openUrl } from "@tauri-apps/plugin-opener";
  import Icon from "./Icon.svelte";
  import { api, type AppSettings, type CloseAction } from "$lib/api";
  import { pushLog } from "$lib/store";

  const ANDROID_DOWNLOAD_URL =
    ((import.meta as any).env?.VITE_RELEASES_URL as string | undefined) ||
    "https://github.com/fengqiao57/echocat/releases";

  let settings: AppSettings | null = null;
  let error = "";

  const closeOptions: Array<{ value: CloseAction; label: string; desc: string }> = [
    { value: "tray", label: "最小化到托盘", desc: "程序继续运行" },
    { value: "quit", label: "退出应用", desc: "断开并关闭" },
    { value: "ask", label: "每次询问", desc: "弹窗选择" },
  ];

  onMount(async () => {
    try {
      settings = await api.getAppSettings();
    } catch (e) {
      pushLog("warn", `读取应用设置失败: ${e}`);
    }
  });

  async function chooseClose(value: CloseAction) {
    if (!settings) return;
    const prev = settings;
    settings = { ...settings, close_action: value };
    try {
      settings = await api.setAppSettings({ close_action: value });
      error = "";
    } catch (e) {
      settings = prev;
      error = String(e);
      pushLog("error", `保存设置失败: ${e}`);
    }
  }

  async function openAndroidDownload() {
    try {
      await openUrl(ANDROID_DOWNLOAD_URL);
    } catch (e) {
      pushLog("error", `打开手机 APP 下载页失败: ${e}`);
    }
  }

  async function toggleAutostart() {
    if (!settings) return;
    const next = !settings.autostart;
    const prev = settings;
    settings = { ...settings, autostart: next };
    try {
      settings = await api.setAppSettings({ autostart: next });
      error = "";
    } catch (e) {
      settings = prev;
      error = String(e);
      pushLog("error", `开机自启动设置失败: ${e}`);
    }
  }
</script>

<div class="card p-5">
  <div class="flex items-center justify-between">
    <h2 class="text-[15px] font-semibold text-ink-900">应用设置</h2>
    <span class="text-[10px] text-ink-400">仅本机</span>
  </div>

  <!-- 关闭窗口行为 -->
  <div class="mt-3">
    <p class="text-[12.5px] font-medium text-ink-800">关闭窗口时</p>
    <p class="mt-0.5 text-[10.5px] leading-snug text-ink-400">
      默认收起到托盘，推流不会中断
    </p>
    <div class="mt-2 space-y-1">
      {#each closeOptions as opt (opt.value)}
        <button
          type="button"
          class="flex w-full items-center gap-2.5 rounded-xl border px-3 py-2 text-left transition-colors {settings?.close_action ===
          opt.value
            ? 'border-brand-500 bg-brand-50'
            : 'border-ink-200 bg-white hover:bg-ink-50'}"
          on:click={() => chooseClose(opt.value)}
        >
          <span
            class="flex h-3.5 w-3.5 shrink-0 items-center justify-center rounded-full border {settings?.close_action ===
            opt.value
              ? 'border-brand-600'
              : 'border-ink-300'}"
          >
            {#if settings?.close_action === opt.value}
              <span class="h-1.5 w-1.5 rounded-full bg-brand-600"></span>
            {/if}
          </span>
          <span
            class="text-[11.5px] font-medium {settings?.close_action === opt.value
              ? 'text-brand-700'
              : 'text-ink-700'}"
          >
            {opt.label}
          </span>
          <span class="ml-auto shrink-0 text-[9.5px] text-ink-400">{opt.desc}</span>
        </button>
      {/each}
    </div>
  </div>

  <!-- 开机自启动 -->
  <button
    type="button"
    class="mt-4 flex w-full items-start gap-3 rounded-xl px-2 py-2 text-left transition-colors hover:bg-ink-50"
    on:click={toggleAutostart}
  >
    <span
      class="relative mt-0.5 flex h-5 w-9 shrink-0 items-center rounded-full transition-colors duration-200 {settings?.autostart
        ? 'bg-brand-600'
        : 'bg-ink-200'}"
    >
      <span
        class="absolute h-4 w-4 rounded-full bg-white shadow-sm transition-transform duration-200 {settings?.autostart
          ? 'translate-x-[18px]'
          : 'translate-x-0.5'}"
      ></span>
    </span>
    <span class="min-w-0 flex-1">
      <span class="block text-[12.5px] font-medium text-ink-800">开机自启动</span>
      <span class="mt-0.5 block text-[10.5px] leading-snug text-ink-400">
        登录 Windows 后自动打开，适合当常驻采集端
      </span>
    </span>
  </button>

  <!-- 手机端 APP：两端配合使用 -->
  <div class="mt-4 border-t border-ink-100 pt-4">
    <p class="px-2 text-[12.5px] font-medium text-ink-800">手机端 APP</p>
    <p class="mt-1 px-2 text-[10.5px] leading-relaxed text-ink-400">
      传声猫必须<b class="text-ink-600">电脑端 + 手机 APP 配合使用</b>：电脑装本客户端，手机装 Android APP，
      连接同一 Wi-Fi 后才能使用摄像头、麦克风和扬声器。少了任意一端都无法工作。
    </p>
    <button
      type="button"
      class="mt-2.5 flex w-full items-center gap-3 rounded-xl border border-ink-200 bg-white px-3 py-2.5 text-left transition-colors hover:border-brand-200 hover:bg-brand-50/40"
      on:click={openAndroidDownload}
    >
      <span class="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-brand-50 text-brand-600">
        <Icon name="download" size={15} />
      </span>
      <span class="min-w-0 flex-1">
        <span class="block text-[12px] font-medium text-ink-800">下载 Android APP</span>
        <span class="mt-0.5 block text-[10px] text-ink-400">打开官网下载区，获取 APK 安装包</span>
      </span>
      <Icon name="chevronRight" size={14} className="shrink-0 text-ink-300" />
    </button>
  </div>

  {#if error}
    <p class="mt-2 rounded-lg bg-danger/10 px-2.5 py-1.5 text-[10.5px] text-danger">
      {error}
    </p>
  {/if}

  <p class="mt-3 flex items-start gap-1.5 rounded-xl bg-ink-50 px-3 py-2.5 text-[10.5px] leading-relaxed text-ink-400">
    <Icon name="settings" size={12} className="mt-0.5 shrink-0" />
    最小化到托盘后，点任务栏右下角的传声猫图标可恢复窗口，右键可退出。
  </p>
</div>
