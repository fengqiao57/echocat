<script lang="ts">
  import { onMount } from "svelte";
  import Icon from "./Icon.svelte";
  import { invoke } from "@tauri-apps/api/core";
  import { pushLog } from "$lib/store";

  interface Prefs {
    output_to_obs: boolean;
    output_to_virtual_mic: boolean;
    local_play: boolean;
    send_system_audio: boolean;
    echo_guard: boolean;
  }

  let prefs: Prefs | null = null;
  let testing = false;

  const rows: Array<{
    key: keyof Prefs;
    title: string;
    desc: string;
    needs: "obs" | "vbcable" | "none";
  }> = [
    {
      key: "local_play",
      title: "本地播放",
      desc: "手机的声音直接从你的扬声器/耳机出来，什么都不用装",
      needs: "none",
    },
    {
      key: "echo_guard",
      title: "防回音",
      desc: "手机当扬声器时暂停本地播放，避免声音被回环采回去",
      needs: "none",
    },
    {
      key: "output_to_obs",
      title: "接入虚拟摄像头",
      desc: "微信/腾讯会议里能选到手机画面",
      needs: "obs",
    },
    {
      key: "output_to_virtual_mic",
      title: "接入虚拟麦克风",
      desc: "会议软件里能选到手机麦克风",
      needs: "vbcable",
    },
    {
      key: "send_system_audio",
      title: "把电脑声音发到手机",
      desc: "手机当扬声器用（实验性）",
      needs: "none",
    },
  ];

  onMount(async () => {
    try {
      prefs = await invoke<Prefs>("get_prefs");
    } catch (e) {
      pushLog("warn", `读取设置失败: ${e}`);
    }
  });

  async function toggle(key: keyof Prefs) {
    if (!prefs) return;
    const next = { ...prefs, [key]: !prefs[key] };
    prefs = next;
    try {
      prefs = await invoke<Prefs>("set_prefs", { prefs: next });
    } catch (e) {
      pushLog("error", `保存设置失败: ${e}`);
    }
  }

  async function testTone() {
    if (testing) return;
    testing = true;
    try {
      const msg = await invoke<string>("test_local_play");
      pushLog("info", msg);
    } catch (e) {
      pushLog("error", `测试失败: ${e}`);
    } finally {
      testing = false;
    }
  }
</script>

<div class="card p-5">
  <div class="flex items-center justify-between">
    <h2 class="text-[15px] font-semibold text-ink-900">输出设置</h2>
    <button
      class="btn-ghost !px-2 !py-1 text-[11px] text-ink-400"
      on:click={testTone}
      disabled={testing}
    >
      <Icon name="speaker" size={12} />
      {testing ? "播放中…" : "测试扬声器"}
    </button>
  </div>

  <div class="mt-3 space-y-1.5">
    {#each rows as row (row.key)}
      <button
        class="group flex w-full items-start gap-3 rounded-xl px-2 py-2 text-left transition-colors hover:bg-ink-50"
        on:click={() => toggle(row.key)}
      >
        <!-- 开关 -->
        <span
          class="relative mt-0.5 flex h-5 w-9 shrink-0 items-center rounded-full transition-colors duration-200 {prefs?.[
            row.key
          ]
            ? 'bg-brand-600'
            : 'bg-ink-200'}"
        >
          <span
            class="absolute h-4 w-4 rounded-full bg-white shadow-sm transition-transform duration-200 {prefs?.[
              row.key
            ]
              ? 'translate-x-[18px]'
              : 'translate-x-0.5'}"
          ></span>
        </span>

        <span class="min-w-0 flex-1">
          <span class="flex items-center gap-1.5">
            <span class="text-[12.5px] font-medium text-ink-800">{row.title}</span>
            {#if row.needs !== "none"}
              <span class="chip shrink-0 bg-ink-100 px-1.5 py-0 text-[9px] leading-4 text-ink-400">
                {row.needs === "obs" ? "需 OBS" : "需 VB-Cable"}
              </span>
            {/if}
          </span>
          <span class="mt-0.5 block text-[10.5px] leading-snug text-ink-400">{row.desc}</span>
        </span>
      </button>
    {/each}
  </div>

  <p class="mt-3 rounded-xl bg-ink-50 px-3 py-2.5 text-[10.5px] leading-relaxed text-ink-400">
    改动会在<b>下次连接</b>时生效。只想听手机的声音？打开「本地播放」就够了，不需要装任何东西。
    <br />
    同时开「本地播放」和「把电脑声音发到手机」时，<b>防回音</b>会暂停本地播放，避免听到自己的回声；
    采集电脑声音时只采真实播放设备，<b>绝不回采虚拟声卡</b>，所以电脑没有声音时也不会把手机麦克风的声音送回去。
  </p>
</div>
