<script lang="ts">
  import Icon from "./Icon.svelte";
  import { pairingCode, pairingQr, refreshCode } from "$lib/store";

  let copied = false;

  async function copyCode() {
    try {
      await navigator.clipboard.writeText($pairingCode);
      copied = true;
      setTimeout(() => (copied = false), 1600);
    } catch {
      /* 剪贴板不可用时静默失败 */
    }
  }
</script>

<div class="card p-6">
  <div class="flex items-start justify-between">
    <div>
      <h2 class="text-[15px] font-semibold text-ink-900">扫码连接</h2>
      <p class="mt-1 text-xs leading-relaxed text-ink-400">
        用手机上的传声猫扫描二维码，<br />或在手机上输入配对码
      </p>
    </div>
    <button
      class="btn-ghost !p-2 text-ink-400"
      on:click={refreshCode}
      title="换一个配对码"
      aria-label="换一个配对码"
    >
      <Icon name="refresh" size={16} />
    </button>
  </div>

  <!-- 二维码 -->
  <div class="mt-5 flex justify-center">
    {#if $pairingQr}
      <div
        class="relative overflow-hidden rounded-2xl border border-ink-200/70 bg-white p-3 shadow-soft"
      >
        <!-- SVG 由 Rust 生成，自带固定宽高，需用容器强制缩放 -->
        <div class="qrcode h-[184px] w-[184px]">
          {@html $pairingQr.svg}
        </div>
      </div>
    {:else}
      <div class="skeleton h-[208px] w-[208px]"></div>
    {/if}
  </div>

  <!-- 配对码 -->
  <div class="mt-5">
    <div class="label text-center">配对码</div>
    <button
      class="group mt-2 flex w-full items-center justify-center gap-2 rounded-2xl border border-ink-200/70 bg-ink-50/60 px-4 py-3 transition-all duration-200 hover:border-brand-200 hover:bg-brand-50/50"
      on:click={copyCode}
    >
      <span class="font-mono text-2xl font-semibold tracking-[0.32em] text-ink-900 tnum">
        {#if $pairingCode}{$pairingCode}{:else}——————{/if}
      </span>
      <span class="text-ink-300 transition-colors group-hover:text-brand-500">
        {#if copied}
          <Icon name="check" size={16} className="text-ok" />
        {:else}
          <Icon name="copy" size={16} />
        {/if}
      </span>
    </button>
  </div>

  <!-- 本机 IP -->
  {#if $pairingQr?.ip}
    <p class="mt-4 text-center text-[11px] text-ink-400">
      本机地址
      <span class="ml-1 font-mono selectable text-ink-500">{$pairingQr.ip}</span>
    </p>
  {/if}
</div>
