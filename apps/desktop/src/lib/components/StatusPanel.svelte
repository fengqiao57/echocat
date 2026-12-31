<script lang="ts">
  import Icon from "./Icon.svelte";
  import {
    formatBitrate,
    formatLatency,
    formatResolution,
    gradeLabel,
    gradeLatency,
    type LatencyGrade,
  } from "$lib/format";
  import { pipelineStats, session, stats } from "$lib/store";

  const gradeColor: Record<LatencyGrade, string> = {
    great: "text-ok",
    good: "text-brand-600",
    fair: "text-warn",
    poor: "text-danger",
  };

  const gradeBg: Record<LatencyGrade, string> = {
    great: "bg-ok",
    good: "bg-brand-500",
    fair: "bg-warn",
    poor: "bg-danger",
  };

  $: streaming = $session.state === "streaming";
  $: latency = $stats?.latency_ms ?? 0;
  $: grade = gradeLatency(latency);
  // 进度条：40ms 以内为满格，超过 160ms 为空
  $: barWidth = streaming
    ? Math.max(4, Math.min(100, 100 - ((latency - 20) / 140) * 100))
    : 0;
</script>

<div class="card overflow-hidden">
  <!-- 顶部条：传输状态 -->
  <div
    class="flex items-center justify-between px-5 py-3 {$session.state === 'streaming'
      ? 'bg-brand-50'
      : 'bg-ink-50'}"
  >
    <div class="flex items-center gap-2">
      <span class="relative flex h-2 w-2">
        {#if streaming}
          <span class="absolute inline-flex h-full w-full animate-pulse-ring rounded-full bg-ok"></span>
        {/if}
        <span
          class="relative inline-flex h-2 w-2 rounded-full {$session.state === 'streaming'
            ? 'bg-ok'
            : 'bg-ink-300'}"
        ></span>
      </span>
      <span
        class="text-[13px] font-medium {$session.state === 'streaming'
          ? 'text-brand-900'
          : 'text-ink-500'}"
      >
        {#if $session.state === "streaming"}
          正在传输
        {:else if $session.state === "connecting"}
          正在连接 {$session.phone_name}
        {:else if $session.state === "negotiating"}
          正在协商参数
        {:else if $session.state === "disconnected"}
          已断开
        {:else}
          未连接
        {/if}
      </span>
    </div>

    {#if $session.state === "idle"}
      <span class="text-[11px] text-ink-400">等待手机连接</span>
    {/if}
  </div>

  {#if streaming}
    <div class="grid grid-cols-3 divide-x divide-ink-100 border-t border-ink-100">
      <!-- 延迟 -->
      <div class="px-5 py-4">
        <div class="flex items-center gap-1.5 text-ink-400">
          <Icon name="clock" size={12} />
          <span class="label !text-[10px]">延迟</span>
        </div>
        <div class="mt-1.5 flex items-baseline gap-1">
          <span class="stat-value {gradeColor[grade]}">{formatLatency(latency)}</span>
        </div>
        <div class="mt-2 h-1 overflow-hidden rounded-full bg-ink-100">
          <div
            class="h-full rounded-full {gradeBg[grade]} transition-all duration-500 ease-spring"
            style="width: {barWidth}%"
          ></div>
        </div>
        <div class="mt-1.5 text-[10px] text-ink-400">{gradeLabel[grade]} · P95 {$stats
            ? formatLatency($stats.p95_ms)
            : "—"}</div>
      </div>

      <!-- 帧率 -->
      <div class="px-5 py-4">
        <div class="flex items-center gap-1.5 text-ink-400">
          <Icon name="play" size={12} />
          <span class="label !text-[10px]">帧率</span>
        </div>
        <div class="mt-1.5">
          <span class="stat-value"
            >{$stats ? $stats.fps.toFixed(0) : "—"}<span class="ml-0.5 text-sm font-normal text-ink-400">fps</span></span
          >
        </div>
        <div class="mt-1.5 text-[10px] text-ink-400">
          {#if $session.state === "streaming"}
            {formatResolution($session.video.width, $session.video.height)}
          {/if}
        </div>
      </div>

      <!-- 码率 -->
      <div class="px-5 py-4">
        <div class="flex items-center gap-1.5 text-ink-400">
          <Icon name="signal" size={12} />
          <span class="label !text-[10px]">码率</span>
        </div>
        <div class="mt-1.5">
          <span class="stat-value">{$stats ? formatBitrate($stats.bitrate) : "—"}</span>
        </div>
        <div class="mt-1.5 text-[10px] text-ink-400">
          丢帧 {$stats ? $stats.dropped_frames : 0}
        </div>
      </div>
    </div>

    <!-- 媒体管线状态 -->
    <div class="border-t border-ink-100 px-5 py-3">
      <div class="mb-2 flex items-center justify-between">
        <span class="label !text-[10px]">媒体管线</span>
        {#if $pipelineStats}
          <span class="font-mono text-[10px] text-ink-400">
            {$pipelineStats.packets_received.toLocaleString()} 包 · 抖动 {$pipelineStats.jitter_depth_ms}ms
          </span>
        {/if}
      </div>
      <div class="grid grid-cols-3 gap-2">
        {#each [
          { key: "video", label: "摄像头输出", active: $pipelineStats?.video_output_active, count: $pipelineStats?.video_frames_in },
          { key: "audio", label: "麦克风输出", active: $pipelineStats?.audio_output_active, count: $pipelineStats?.audio_frames_in },
          { key: "loopback", label: "电脑声音", active: $pipelineStats?.loopback_active, count: null },
        ] as ch (ch.key)}
          <div
            class="rounded-xl border px-2.5 py-2 {ch.active
              ? 'border-ok/30 bg-ok/5'
              : 'border-ink-200/70 bg-ink-50/40'}"
          >
            <div class="flex items-center gap-1.5">
              <span class="h-1.5 w-1.5 rounded-full {ch.active ? 'bg-ok' : 'bg-ink-300'}"></span>
              <span class="text-[10px] font-medium {ch.active ? 'text-ink-700' : 'text-ink-400'}">
                {ch.label}
              </span>
            </div>
            <div class="mt-1 font-mono text-[10px] text-ink-400 tnum">
              {#if ch.active}
                {ch.count != null ? `${ch.count} 帧` : "运行中"}
              {:else}
                未启用
              {/if}
            </div>
          </div>
        {/each}
      </div>
    </div>

    <!-- 媒体轨状态 -->
    {#if $session.state === "streaming"}
      <div class="flex flex-wrap gap-2 border-t border-ink-100 px-5 py-3">
        <span
          class="chip {$session.features.camera ? 'bg-ok/10 text-ok' : 'bg-ink-100 text-ink-400'}"
        >
          <Icon name="camera" size={11} />
          {$session.features.camera ? "摄像头已开" : "摄像头关"}
        </span>
        <span
          class="chip {$session.features.microphone ? 'bg-ok/10 text-ok' : 'bg-ink-100 text-ink-400'}"
        >
          <Icon name="microphone" size={11} />
          {$session.features.microphone ? "麦克风已开" : "麦克风关"}
        </span>
        <span
          class="chip {$session.features.speaker ? 'bg-ok/10 text-ok' : 'bg-ink-100 text-ink-400'}"
        >
          <Icon name="speaker" size={11} />
          {$session.features.speaker ? "扬声器已开" : "扬声器关"}
        </span>
      </div>
    {/if}
  {:else if $session.state === "disconnected"}
    <div class="border-t border-ink-100 px-5 py-4">
      <p class="text-xs text-ink-500">
        <span class="text-danger">{$session.reason}</span>
      </p>
    </div>
  {:else}
    <div class="border-t border-ink-100 px-5 py-5">
      <div class="flex items-center gap-3 text-ink-300">
        <div class="flex h-10 w-10 items-center justify-center rounded-xl bg-ink-50">
          <Icon name="plug" size={18} />
        </div>
        <div>
          <p class="text-xs font-medium text-ink-500">连接后，本机会自动注册资源</p>
          <p class="mt-0.5 text-[11px] text-ink-400">
            微信 / 腾讯会议 / Zoom / OBS 中即可选择手机摄像头与麦克风
          </p>
        </div>
      </div>
    </div>
  {/if}
</div>
