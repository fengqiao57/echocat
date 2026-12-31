<script lang="ts">
  import { onMount } from "svelte";
  import Icon from "$lib/components/Icon.svelte";
  import PhoneCard from "$lib/components/PhoneCard.svelte";
  import PairingPanel from "$lib/components/PairingPanel.svelte";
  import StatusPanel from "$lib/components/StatusPanel.svelte";
  import EnvironmentPanel from "$lib/components/EnvironmentPanel.svelte";
  import OnboardingPanel from "$lib/components/OnboardingPanel.svelte";
  import OutputSettings from "$lib/components/OutputSettings.svelte";
  import AppSettings from "$lib/components/AppSettings.svelte";
  import VersionPanel from "$lib/components/VersionPanel.svelte";
  import LogPanel from "$lib/components/LogPanel.svelte";
  import { api, events } from "$lib/api";
  import { openUrl } from "@tauri-apps/plugin-opener";
  import {
    boot,
    disconnect,
    fatalError,
    init,
    isStreaming,
    loading,
    phones,
    pushLog,
    recheckEnvironment,
  } from "$lib/store";

  // 开源版默认关闭在线更新；如需启用，可在构建前设置 VITE_UPDATE_API。
  const UPDATE_API =
    ((import.meta as any).env?.VITE_UPDATE_API as string | undefined) ?? "";
  const OFFICIAL_SITE =
    ((import.meta as any).env?.VITE_OFFICIAL_SITE as string | undefined) ||
    "https://github.com/fengqiao57/echocat";
  const RELEASES_URL =
    ((import.meta as any).env?.VITE_RELEASES_URL as string | undefined) ||
    "https://github.com/fengqiao57/echocat/releases";
  const APP_VERSION = "0.1.6";
  let updateInfo: { latest: string; url: string; notes: string } | null = null;
  let showUpdateModal = false;
  let checkingUpdate = false;
  let updateNotice = "";
  let updateNoticeTimer: ReturnType<typeof setTimeout> | null = null;

  function flashUpdateNotice(text: string) {
    updateNotice = text;
    if (updateNoticeTimer) clearTimeout(updateNoticeTimer);
    updateNoticeTimer = setTimeout(() => {
      updateNotice = "";
    }, 3500);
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
   * 检查更新（同时向服务端上报一次启动统计：device / version / client）。
   *
   * - 启动、进入设置页：静默检查，发现新版本时在顶栏版本号与设置页菜单里标出。
   * - 手动点击版本号：有更新直接弹更新框；已是最新 / 失败给短暂文字反馈。
   */
  async function checkUpdate(manual = false, popup = false) {
    if (checkingUpdate) return;
    if (!UPDATE_API) {
      if (manual) flashUpdateNotice("开源版未配置更新服务");
      return;
    }
    if (manual) {
      checkingUpdate = true;
      updateNotice = "";
    }
    const ctrl = new AbortController();
    const abortTimer = setTimeout(() => ctrl.abort(), 8000);
    try {
      const res = await fetch(
        `${UPDATE_API}?device=windows&version=${APP_VERSION}&client=${clientId()}`,
        { cache: "no-store", signal: ctrl.signal },
      );
      if (!res.ok) {
        if (manual) flashUpdateNotice("检查更新失败，请稍后再试");
        return;
      }
      const data = await res.json();
      if (data.updateAvailable) {
        updateInfo = {
          latest: data.latest,
          url: data.url,
          notes: data.notesText || data.notes || "",
        };
        if (popup) showUpdateModal = true;
      } else {
        updateInfo = null;
        if (manual) flashUpdateNotice("已是最新版本");
      }
    } catch {
      /* 离线时静默；手动检查时给出提示 */
      if (manual) flashUpdateNotice("网络不可用，检查失败");
    } finally {
      clearTimeout(abortTimer);
      if (manual) checkingUpdate = false;
    }
  }

  function onVersionClick() {
    if (updateInfo) {
      showUpdateModal = true;
      return;
    }
    void checkUpdate(true, true);
  }

  async function openUpdate() {
    if (!updateInfo) return;
    try {
      const target = updateInfo.url?.startsWith("/")
        ? new URL(updateInfo.url, OFFICIAL_SITE).href
        : updateInfo.url || RELEASES_URL;
      await openUrl(target);
      // 用户可能尚未更新，保留「发现新版本」标记
      showUpdateModal = false;
    } catch (e) {
      pushLog("error", `打开下载页失败: ${e}`);
    }
  }

  const DOWNLOAD_URL = RELEASES_URL;

  async function openAndroidApp() {
    try {
      await openUrl(DOWNLOAD_URL);
    } catch (e) {
      pushLog("error", `打开下载页失败: ${e}`);
    }
  }

  type Page = "home" | "settings";
  let page: Page = "home";

  async function openSettings() {
    page = "settings";
    // 每次进入设置页都静默检查一遍更新
    void checkUpdate();
  }

  // 「关闭窗口 → 每次询问」时由后端推事件过来
  let closeAsk = false;
  let rememberClose = false;

  /**
   * 内置环境版（with-env / with-env-offline）：首次启动自动静默安装缺失的
   * OBS Studio 与 VB-Cable，只弹一次管理员授权（UAC），不再要求用户手动点安装。
   * 轻量版没有内置安装包时命令直接返回 attempted=false，不会打扰。
   */
  // 内置环境自动安装失败 / 需要重启时的顶部提示（避免只沉在左下角日志里）
  let envInstallAlert = "";
  let envInstallRetrying = false;

  async function autoInstallBundledEnv(retry = false) {
    if (!(window as any).__TAURI_INTERNALS__) return;
    if (!retry) {
      try {
        if (sessionStorage.getItem("echocat-env-auto-tried")) return;
        sessionStorage.setItem("echocat-env-auto-tried", "1");
      } catch {
        return;
      }
    }
    envInstallRetrying = true;
    try {
      const r = await api.autoInstallBundledEnvironment();
      if (r.attempted) {
        pushLog("info", r.message);
        envInstallAlert = r.message.includes("重启") ? r.message : "";
        await recheckEnvironment();
      } else if (retry) {
        envInstallAlert = "";
      }
    } catch (e) {
      pushLog("error", `内置运行环境自动安装未完成: ${e}`);
      envInstallAlert = String(e);
      await recheckEnvironment();
    } finally {
      envInstallRetrying = false;
    }
  }

  onMount(() => {
    init();
    void checkUpdate();
    // 等首屏渲染完再发起（若需要 UAC，避免启动白屏时弹窗）
    setTimeout(() => void autoInstallBundledEnv(), 900);

    let unlisten: (() => void) | undefined;
    let disposed = false;
    events
      .onCloseRequested(() => {
        rememberClose = false;
        closeAsk = true;
      })
      .then((u) => {
        if (disposed) u();
        else unlisten = u;
      });

    return () => {
      disposed = true;
      unlisten?.();
    };
  });

  async function resolveClose(choice: "tray" | "quit") {
    closeAsk = false;
    try {
      await api.resolveClose(choice, rememberClose);
    } catch (e) {
      pushLog("error", `关闭失败: ${e}`);
    }
  }
</script>

<div class="flex h-full flex-col bg-ink-50">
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
          <button class="rounded-xl border border-ink-200 px-3 py-2 text-[12px] font-medium text-ink-600" on:click={() => (showUpdateModal = false)}>稍后</button>
          <button class="rounded-xl bg-brand-600 px-3 py-2 text-[12px] font-medium text-white" on:click={openUpdate}>去下载</button>
        </div>
      </div>
    </div>
  {/if}


  <!-- 标题栏 -->
  <header class="drag-region flex h-16 shrink-0 items-center justify-between border-b border-ink-200/60 bg-white/70 px-6 backdrop-blur-xl">
    <div class="flex items-center gap-3">
      <!-- Logo：一个抽象的「投送」标记 -->
      <div
        class="relative flex h-9 w-9 shrink-0 items-center justify-center overflow-hidden rounded-xl border border-ink-200/70 bg-white shadow-soft"
      >
        <img src="/logo.png" alt="" class="h-full w-full object-contain p-0.5" />
      </div>
      <div>
        <h1 class="text-[15px] font-semibold leading-tight text-ink-900">传声猫</h1>
        <p class="text-[10px] text-ink-400">手机 → 电脑 · 局域网直连</p>
      </div>
    </div>

    <div class="no-drag flex items-center gap-2">
      {#if $isStreaming}
        <button class="btn-soft !py-1.5 text-[12px]" on:click={disconnect}>
          <Icon name="stop" size={13} />
          断开
        </button>
      {/if}
      <button
        class="rounded-lg px-2 py-1 text-[10px] transition-colors disabled:opacity-60 {updateInfo
          ? 'bg-brand-600 font-medium text-white hover:bg-brand-700'
          : 'bg-ink-100 font-mono text-ink-500 hover:bg-ink-200 hover:text-ink-700'}"
        title={updateInfo ? `发现新版本 v${updateInfo.latest}，点击查看` : "点击检查更新"}
        aria-label="检查更新"
        on:click={onVersionClick}
        disabled={checkingUpdate}
      >
        {#if checkingUpdate}
          检查中…
        {:else if updateInfo}
          发现新版本 v{updateInfo.latest}
        {:else if updateNotice}
          {updateNotice}
        {:else}
          v{$boot?.version ?? APP_VERSION}
        {/if}
      </button>
      <button
        class="flex h-7 w-7 items-center justify-center rounded-lg transition-colors {page ===
        'settings'
          ? 'bg-brand-50 text-brand-600'
          : 'text-ink-400 hover:bg-ink-100 hover:text-ink-700'}"
        title="设置"
        aria-label="设置"
        on:click={openSettings}
      >
        <Icon name="settings" size={16} />
      </button>
    </div>
  </header>

  {#if envInstallAlert}
    <div
      class="flex items-start gap-3 border-b border-warn/20 bg-warn/5 px-6 py-2.5 text-[11.5px] leading-relaxed text-ink-700"
      role="alert"
    >
      <span class="mt-0.5 shrink-0 text-warn"><Icon name="warning" size={14} /></span>
      <p class="min-w-0 flex-1 selectable break-words">{envInstallAlert}</p>
      <div class="flex shrink-0 items-center gap-1.5">
        <button
          class="btn-soft !px-2.5 !py-1 text-[11px]"
          on:click={() => autoInstallBundledEnv(true)}
          disabled={envInstallRetrying}
        >
          {envInstallRetrying ? "安装中…" : "重试"}
        </button>
        <button
          class="btn-ghost !px-2 !py-1 text-[11px]"
          on:click={() => (envInstallAlert = "")}
          disabled={envInstallRetrying}
        >
          关闭
        </button>
      </div>
    </div>
  {/if}

  <!-- 主体 -->
  {#if $fatalError}
    <div class="flex flex-1 items-center justify-center p-8">
      <div class="card max-w-md p-8 text-center">
        <div class="mx-auto flex h-12 w-12 items-center justify-center rounded-2xl bg-danger/10 text-danger">
          <Icon name="warning" size={22} />
        </div>
        <h2 class="mt-4 text-[15px] font-semibold text-ink-900">启动失败</h2>
        <p class="mt-2 selectable text-xs leading-relaxed text-ink-500">{$fatalError}</p>
      </div>
    </div>
  {:else if $loading}
    <div class="flex flex-1 items-center justify-center">
      <div class="flex flex-col items-center gap-3">
        <span class="h-6 w-6 animate-spin rounded-full border-2 border-brand-200 border-t-brand-600"></span>
        <p class="text-xs text-ink-400">正在启动…</p>
      </div>
    </div>
  {:else if page === "settings"}
    <!-- 设置页：所有设置集中在这里 -->
    <main class="min-h-0 flex-1 overflow-y-auto p-6">
      <div class="mx-auto max-w-5xl space-y-5">
        <div class="flex items-center gap-3">
          <button
            class="btn-ghost !px-2 !py-1.5 text-[12px]"
            on:click={() => (page = "home")}
          >
            <span class="inline-block rotate-180">
              <Icon name="chevronRight" size={14} />
            </span>
            返回
          </button>
          <div>
            <h1 class="text-[16px] font-semibold leading-tight text-ink-900">设置</h1>
            <p class="mt-0.5 text-[10.5px] text-ink-400">
              输出、窗口行为、开机启动与运行环境
            </p>
          </div>
        </div>

        <div class="mx-auto max-w-4xl space-y-5">
          <!-- 两端配合使用说明 -->
          <div class="rounded-2xl border border-brand-100 bg-brand-50/60 px-4 py-3 text-[11px] leading-relaxed text-ink-600">
            <span class="font-semibold text-brand-700">电脑端与手机 APP 必须配合使用：</span>
            电脑端负责接收手机的摄像头、麦克风和扬声器；手机需安装 Android 版「传声猫」APP，并与电脑处于同一 Wi-Fi，或通过数据线连接手机并在手机上开启「USB 网络共享」。安装包可在下方「应用设置 → 下载 Android APP」获取，或
            <button class="font-medium text-brand-600 underline underline-offset-2 hover:text-brand-700" on:click={openAndroidApp}>
              打开发布页
            </button>。
          </div>

          <!-- 输出设置：本地播放 / 虚拟摄像头 / 虚拟麦克风 / 电脑声音 -->
          <OutputSettings />

          <!-- 应用设置：关闭行为 / 开机自启动 / 手机 APP 下载 -->
          <AppSettings />

          <!-- 版本与更新：当前版本 / 发现新版本 -->
          <VersionPanel
            version={$boot?.version ?? APP_VERSION}
            {updateInfo}
            {checkingUpdate}
            {updateNotice}
            onCheck={() => checkUpdate(true, true)}
            onOpenUpdate={() => (showUpdateModal = true)}
          />

          <!-- 运行环境：OBS / VB-Cable 检测与一键安装 -->
          <EnvironmentPanel />
        </div>

        <p class="pb-2 text-center text-[10px] text-ink-400">
          传声猫 EchoCat · 局域网直连 · 完全离线 · MIT License
        </p>
      </div>
    </main>
  {:else}
    <main class="min-h-0 flex-1 overflow-y-auto p-6">
      <div class="mx-auto grid max-w-6xl grid-cols-1 gap-5 md:grid-cols-[minmax(0,1fr)_290px]">
        <!-- 左列 -->
        <div class="min-w-0 space-y-5">
          <!-- 首次使用引导（全部完成时自动收起） -->
          <OnboardingPanel />

          <!-- 状态 -->
          <StatusPanel />

          <!-- 设备列表 -->
          <section>
            <div class="mb-3 flex items-center justify-between px-1">
              <div class="flex items-center gap-2">
                <h2 class="text-[13px] font-semibold text-ink-900">附近的手机</h2>
                {#if $phones.length > 0}
                  <span class="chip bg-brand-50 text-brand-700">
                    {$phones.length} 台在线
                  </span>
                {/if}
              </div>
              <span class="flex items-center gap-1.5 text-[11px] text-ink-400">
                <span class="h-1.5 w-1.5 animate-breathe rounded-full bg-ok"></span>
                自动发现中
              </span>
            </div>

            {#if $phones.length > 0}
              <div class="space-y-2.5">
                {#each $phones as phone (phone.device.id)}
                  <PhoneCard {phone} />
                {/each}
              </div>
            {:else}
              <!-- 空状态 -->
              <div class="card flex flex-col items-center justify-center px-6 py-12 text-center">
                <div class="relative flex h-14 w-14 items-center justify-center rounded-2xl bg-ink-50 text-ink-300">
                  <Icon name="phone" size={26} />
                  <span class="absolute -right-1 -top-1 flex h-4 w-4 items-center justify-center rounded-full bg-brand-100 text-brand-600">
                    <Icon name="wifi" size={10} />
                  </span>
                </div>
                <h3 class="mt-4 text-[14px] font-medium text-ink-700">还没有发现手机</h3>
                <p class="mt-1.5 max-w-xs text-xs leading-relaxed text-ink-400">
                  传声猫需要<b class="text-ink-600">电脑端与手机 APP 配合使用</b>：确保手机与电脑连接<b>同一个 Wi-Fi</b>，或用<b>数据线</b>连接并在手机开启「USB 网络共享」，
                  并在手机上安装、打开传声猫 APP，即可自动出现。
                </p>
                <div class="mt-4 flex items-center gap-2 text-[11px] text-ink-400">
                  <span class="chip bg-ink-100 text-ink-500">① 连同一 Wi-Fi 或数据线</span>
                  <span class="chip bg-ink-100 text-ink-500">② 打开手机 APP</span>
                  <span class="chip bg-ink-100 text-ink-500">③ 点一下连接</span>
                </div>
                <button
                  class="mt-4 flex items-center gap-1.5 text-[11.5px] font-medium text-brand-600 transition-colors hover:text-brand-700"
                  on:click={openAndroidApp}
                >
                  <Icon name="download" size={13} />
                  还没有安装手机 APP？下载 Android 端
                </button>
              </div>
            {/if}
          </section>

          <!-- 日志 -->
          <div class="h-44">
            <LogPanel />
          </div>
        </div>

        <!-- 右列 -->
        <aside class="space-y-5">
          <PairingPanel />

          <!-- 使用提示 -->
          <div class="card p-5">
            <h2 class="text-[13px] font-semibold text-ink-900">连上之后怎么用</h2>
            <ol class="mt-3 space-y-2.5">
              {#each [
                { n: "1", t: "打开会议软件", d: "微信 / 腾讯会议 / Zoom" },
                { n: "2", t: "选「OBS Virtual Camera」", d: "作为摄像头" },
                { n: "3", t: "选「CABLE Output」", d: "作为麦克风" },
              ] as step (step.n)}
                <li class="flex gap-2.5">
                  <span class="flex h-5 w-5 shrink-0 items-center justify-center rounded-md bg-brand-50 text-[10px] font-semibold text-brand-700">
                    {step.n}
                  </span>
                  <div class="min-w-0">
                    <p class="text-[12px] font-medium leading-tight text-ink-700">{step.t}</p>
                    <p class="mt-0.5 text-[10px] text-ink-400">{step.d}</p>
                  </div>
                </li>
              {/each}
            </ol>
            <p class="mt-3 text-[10px] leading-relaxed text-ink-400">
              必须电脑端 + 手机 APP 两端配合使用：手机需安装传声猫 Android APP，并打开电脑端显示的二维码
              或配对码来连接。运行环境、开机自启动、关闭行为与手机 APP 下载都在右上角「设置」里。
            </p>
          </div>
        </aside>
      </div>
    </main>
  {/if}

  <!-- 关闭窗口确认（设置里选了「每次询问」才出现） -->
  {#if closeAsk}
    <div class="fixed inset-0 z-50 flex items-center justify-center bg-ink-900/30 p-6 backdrop-blur-sm">
      <div class="card w-full max-w-sm p-6">
        <div class="flex items-start gap-3">
          <div class="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-brand-50 text-brand-600">
            <Icon name="stop" size={16} />
          </div>
          <div class="min-w-0">
            <h2 class="text-[15px] font-semibold text-ink-900">关闭传声猫？</h2>
            <p class="mt-1 text-[11.5px] leading-relaxed text-ink-500">
              最小化到托盘后程序继续运行，手机的画面和声音仍会继续传输。
            </p>
          </div>
        </div>

        <label class="mt-4 flex items-center gap-2 text-[11px] text-ink-500">
          <input
            type="checkbox"
            class="h-3.5 w-3.5 accent-brand-600"
            bind:checked={rememberClose}
          />
          记住我的选择（以后可在「应用设置」修改）
        </label>

        <div class="mt-5 flex justify-end gap-2">
          <button class="btn-soft !py-1.5 text-[12px]" on:click={() => (closeAsk = false)}>
            取消
          </button>
          <button class="btn-soft !py-1.5 text-[12px]" on:click={() => resolveClose("quit")}>
            退出应用
          </button>
          <button class="btn-primary !py-1.5 text-[12px]" on:click={() => resolveClose("tray")}>
            最小化到托盘
          </button>
        </div>
      </div>
    </div>
  {/if}
</div>
