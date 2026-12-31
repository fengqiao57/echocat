<script lang="ts">
  import { onMount } from "svelte";
  import { invoke } from "@tauri-apps/api/core";
  import Icon from "./Icon.svelte";
  import { environment, pushLog, recheckEnvironment } from "$lib/store";

  $: env = $environment;
  let installing: "obs" | "vbcable" | null = null;
  let bundled: { obs: boolean; vbcable: boolean } | null = null;
  let installError = "";

  interface Item {
    key: "obs" | "vbcable";
    title: string;
    desc: string;
    ok: boolean;
    missing: boolean;
  }

  onMount(async () => {
    try {
      bundled = await invoke<{ obs: boolean; vbcable: boolean }>(
        "get_bundled_environment",
      );
    } catch {
      /* 没有内置包时保持 null，按钮会退回官网下载 */
    }
  });

  async function install(key: "obs" | "vbcable") {
    installing = key;
    installError = "";
    try {
      const msg = await invoke<string>("install_environment", { target: key });
      pushLog("info", msg);
      await recheckEnvironment();
    } catch (e) {
      pushLog("error", `安装失败: ${e}`);
      installError = String(e);
      await recheckEnvironment();
    } finally {
      installing = null;
    }
  }

  $: items = env
    ? ([
        {
          key: "obs",
          title: "OBS Studio",
          desc: "提供虚拟摄像头",
          ok: env.obs_camera,
          missing: !env.obs_camera,
        },
        {
          key: "vbcable",
          title: "VB-Cable",
          desc: "提供虚拟声卡（麦克风 / 扬声器）",
          ok: env.virtual_audio_in && env.virtual_audio_out,
          missing: !(env.virtual_audio_in && env.virtual_audio_out),
        },
      ] as Item[])
    : [];
</script>

<div class="card p-5">
  <div class="flex items-center justify-between">
    <h2 class="text-[15px] font-semibold text-ink-900">运行环境</h2>
    <button
      class="btn-ghost !px-2 !py-1 text-[11px] text-ink-400"
      on:click={recheckEnvironment}
    >
      <Icon name="refresh" size={12} />
      重新检测
    </button>
  </div>

  {#if !env}
    <div class="mt-4 space-y-2">
      <div class="skeleton h-14 w-full"></div>
      <div class="skeleton h-14 w-full"></div>
    </div>
  {:else}
    <div class="mt-3 space-y-2">
      {#each items as item (item.key)}
        <div
          class="flex items-center gap-3 rounded-2xl border px-3.5 py-3 transition-colors {item.ok
            ? 'border-ink-200/70 bg-ink-50/40'
            : 'border-warn/30 bg-warn/5'}"
        >
          <div
            class="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg {item.ok
              ? 'bg-ok/10 text-ok'
              : 'bg-warn/10 text-warn'}"
          >
            <Icon name={item.ok ? "check" : "warning"} size={16} />
          </div>

          <div class="min-w-0 flex-1">
            <div class="text-[13px] font-medium text-ink-800">{item.title}</div>
            <div class="mt-0.5 truncate text-[11px] text-ink-400">{item.desc}</div>
          </div>

          {#if item.missing}
            <button
              class="btn-soft !px-2.5 !py-1.5 text-[11px]"
              on:click={() => install(item.key)}
              disabled={installing === item.key}
            >
              <Icon name="download" size={12} />
              {installing === item.key ? "安装中…" : "安装"}
            </button>
          {:else}
            <span class="chip bg-ok/10 text-ok">就绪</span>
          {/if}
        </div>
      {/each}
    </div>

    {#if installError}
      <div class="mt-3 rounded-xl border border-danger/20 bg-danger/5 px-3.5 py-2.5 text-[11px] leading-relaxed text-ink-700">
        <div class="flex items-start gap-2">
          <span class="mt-0.5 shrink-0 text-danger"><Icon name="warning" size={13} /></span>
          <p class="min-w-0 flex-1 selectable break-words">{installError}</p>
          <button
            class="shrink-0 text-ink-400 transition-colors hover:text-ink-600"
            on:click={() => (installError = "")}
            aria-label="关闭安装错误提示"
          >✕</button>
        </div>
      </div>
    {/if}

    <!-- 未就绪时给操作指引 -->
    {#if !(env.obs_camera && env.virtual_audio_in && env.virtual_audio_out)}
      <div class="mt-3 rounded-xl bg-ink-50 px-3.5 py-3">
        <p class="text-[11px] leading-relaxed text-ink-500">
          安装完成后会自动刷新并重新检测。OBS 安装时会自动注册虚拟摄像头驱动；
          VB-Cable 若未立即出现 CABLE 设备（尤其此前安装/卸载过时），请先重启 Windows，再点「重新检测」或「安装」。
        </p>
      </div>
    {:else}
      <div class="mt-3 rounded-xl bg-ok/5 px-3.5 py-3">
        <p class="text-[11px] leading-relaxed text-ink-500">
          <span class="font-medium text-ok">环境已就绪。</span>
          连接手机后，在微信 / 腾讯会议中选择
          <span class="font-medium text-ink-600">OBS Virtual Camera</span> 作为摄像头，选
          <span class="font-medium text-ink-600">CABLE Output</span> 作为麦克风即可。
        </p>
      </div>
    {/if}

    <p class="mt-2 flex items-center gap-1.5 text-[10px] text-ink-400">
      <Icon name="download" size={11} />
      {#if bundled?.obs && bundled?.vbcable}
        安装包已内置，缺失时可离线安装（需管理员权限）
      {:else if bundled?.obs || bundled?.vbcable}
        部分安装包已内置；缺失时仍可打开官网下载
      {:else}
        未内置安装包：缺失时会打开官网下载页
      {/if}
    </p>
  {/if}
</div>
