<script lang="ts">
  import Icon from "./Icon.svelte";

  export let version = "0.1.0";
  export let updateInfo: { latest: string; url: string; notes: string } | null = null;
  export let checkingUpdate = false;
  export let updateNotice = "";
  export let onCheck: () => void = () => {};
  export let onOpenUpdate: () => void = () => {};
</script>

<div class="card p-5">
  <div class="flex items-center justify-between">
    <h2 class="text-[15px] font-semibold text-ink-900">版本与更新</h2>
    <span class="text-[10px] text-ink-400">启动时自动检查</span>
  </div>

  <div class="mt-3 space-y-1">
    <!-- 发现新版本：独立菜单项，点击打开更新框 -->
    {#if updateInfo}
      <button
        type="button"
        class="flex w-full items-center gap-3 rounded-xl border border-brand-200 bg-brand-50/70 px-3 py-2.5 text-left transition-colors hover:border-brand-300 hover:bg-brand-50"
        on:click={onOpenUpdate}
      >
        <span class="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-brand-600 text-white">
          <Icon name="download" size={15} />
        </span>
        <span class="min-w-0 flex-1">
          <span class="block text-[12px] font-semibold text-brand-700">发现新版本 v{updateInfo.latest}</span>
          <span class="mt-0.5 block text-[10px] leading-snug text-brand-600/80">
            点击查看更新说明并去下载
          </span>
        </span>
        <Icon name="chevronRight" size={14} className="shrink-0 text-brand-500" />
      </button>
    {/if}

    <!-- 当前版本：点击检查更新 -->
    <button
      type="button"
      class="flex w-full items-center gap-3 rounded-xl px-3 py-2.5 text-left transition-colors hover:bg-ink-50 disabled:cursor-not-allowed disabled:opacity-60"
      on:click={onCheck}
      disabled={checkingUpdate}
    >
      <span class="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-ink-100 text-ink-500">
        <Icon name="refresh" size={15} />
      </span>
      <span class="min-w-0 flex-1">
        <span class="block text-[12px] font-medium text-ink-800">当前版本</span>
        <span class="mt-0.5 block text-[10px] text-ink-400">
          {#if checkingUpdate}
            正在检查更新…
          {:else if updateNotice}
            {updateNotice}
          {:else}
            点击检查是否有新版本
          {/if}
        </span>
      </span>
      <span class="shrink-0 font-mono text-[11px] text-ink-500">v{version}</span>
      <span class="shrink-0 text-[11px] font-medium text-brand-600">
        {checkingUpdate ? "检查中…" : "检查更新"}
      </span>
    </button>
  </div>
</div>
