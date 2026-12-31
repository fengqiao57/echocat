<script lang="ts">
  import Icon from "./Icon.svelte";
  import type { DiscoveredPhone } from "$lib/api";
  import { avatarText, avatarGradient, relativeTime } from "$lib/format";
  import { isBusy } from "$lib/store";
  import { connect, session } from "$lib/store";

  export let phone: DiscoveredPhone;

  $: busy = $session.state === "connecting" && $session.phone_name === phone.device.name;
  $: disabled = $isBusy || phone.busy;

  /**
   * 点击手机卡片 → 在手机上弹出确认框 → 用户允许后连上。
   *
   * # 流程
   *
   * ```text
   * PC 点卡片
   *   → PC 连 手机:47130，发 ConnectRequest
   *   → 手机弹「电脑请求连接」对话框
   *   → 用户点「允许」
   *   → 手机回 ConnectAccepted，并主动连回 PC:47120 推流
   * ```
   *
   * # 为什么要手机确认
   *
   * 连上来等于对方能用你的摄像头和麦克风，属于隐私敏感操作，
   * 必须由手机端用户显式同意 —— 这也是主流同类软件的做法。
   *
   * # 与「手机主动连 PC」的关系
   *
   * 两条路都保留：
   * - 手机端扫码 / 手输 → 手机发起
   * - PC 端点卡片 → PC 发起，手机确认
   *
   * 确认之后走的都是同一条 「手机推流」 路径，不存在两套媒体链路。
   */
  function onClick() {
    if (disabled) return;
    void connect(phone.device.id);
  }
</script>

<button
  class="card card-hover group w-full p-4 text-left disabled:opacity-60 disabled:hover:translate-y-0 disabled:hover:shadow-soft"
  on:click={onClick}
  {disabled}
>
  <div class="flex items-center gap-3.5">
    <!-- 头像 -->
    <div
      class="relative flex h-12 w-12 shrink-0 items-center justify-center rounded-2xl bg-gradient-to-br {avatarGradient(
        phone.device.id,
      )} text-lg font-semibold text-white shadow-soft"
    >
      {avatarText(phone.device.name)}
      {#if !phone.busy}
        <span
          class="absolute -bottom-0.5 -right-0.5 h-3.5 w-3.5 rounded-full border-2 border-white bg-ok"
        ></span>
      {/if}
    </div>

    <!-- 信息 -->
    <div class="min-w-0 flex-1">
      <div class="flex items-center gap-2">
        <span class="truncate text-[15px] font-semibold text-ink-900">
          {phone.device.name}
        </span>
        {#if phone.wired}
          <span class="chip bg-brand-50 text-brand-700">数据线</span>
        {/if}
        {#if phone.busy}
          <span class="chip bg-warn/10 text-warn">使用中</span>
        {/if}
        {#if busy}
          <span class="chip bg-brand-50 text-brand-700">连接中</span>
        {/if}
      </div>

      <div class="mt-1 flex items-center gap-2.5 text-xs text-ink-400">
        <span class="flex items-center gap-1 truncate">
          <Icon name={phone.wired ? "plug" : "wifi"} size={12} />
          <span class="truncate font-mono">{phone.address}</span>
        </span>
        <span class="text-ink-300">·</span>
        <span class="shrink-0">{relativeTime(phone.last_seen_ms)}</span>
      </div>

      <!-- 能力标签 -->
      <div class="mt-2 flex flex-wrap items-center gap-1.5">
        {#if phone.device.capabilities.camera}
          <span class="chip bg-ink-100 text-ink-600">
            <Icon name="camera" size={11} /> 摄像头
          </span>
        {/if}
        {#if phone.device.capabilities.microphone}
          <span class="chip bg-ink-100 text-ink-600">
            <Icon name="microphone" size={11} /> 麦克风
          </span>
        {/if}
        {#if phone.device.capabilities.speaker}
          <span class="chip bg-ink-100 text-ink-600">
            <Icon name="speaker" size={11} /> 扬声器
          </span>
        {/if}
      </div>
    </div>

    <!-- 动作 -->
    <div class="shrink-0 self-center text-ink-300 transition-transform duration-200 group-hover:translate-x-0.5 group-hover:text-brand-600">
      {#if busy}
        <span class="inline-block h-4 w-4 animate-spin rounded-full border-2 border-brand-200 border-t-brand-600"></span>
      {:else}
        <Icon name="chevronRight" size={18} />
      {/if}
    </div>
  </div>
</button>
