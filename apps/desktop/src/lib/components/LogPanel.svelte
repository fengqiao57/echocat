<script lang="ts">
  import { logs } from "$lib/store";

  const levelColor: Record<string, string> = {
    info: "text-ink-400",
    warn: "text-warn",
    error: "text-danger",
    debug: "text-ink-300",
  };
</script>

<div class="card flex h-full min-h-0 flex-col p-4">
  <div class="flex items-center justify-between">
    <h2 class="text-[13px] font-semibold text-ink-900">运行日志</h2>
    <span class="text-[10px] text-ink-400">{$logs.length} 条</span>
  </div>

  <div class="mt-3 min-h-0 flex-1 space-y-1 overflow-y-auto pr-1">
    {#if $logs.length === 0}
      <p class="py-6 text-center text-[11px] text-ink-300">暂无日志</p>
    {:else}
      {#each $logs as log (log.id)}
        <div class="flex gap-2 py-0.5 text-[11px] leading-relaxed animate-fade-up">
          <span class="shrink-0 font-mono text-ink-300 tnum">{log.time}</span>
          <span class="min-w-0 flex-1 selectable {levelColor[log.level] ?? 'text-ink-500'}">
            {log.message}
          </span>
        </div>
      {/each}
    {/if}
  </div>
</div>
