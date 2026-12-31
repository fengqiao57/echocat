<script lang="ts">
  import { onMount } from "svelte";
  import { invoke } from "@tauri-apps/api/core";
  import { listen, type UnlistenFn } from "@tauri-apps/api/event";
  import Icon from "./Icon.svelte";
  import { pushLog, recheckEnvironment } from "$lib/store";

  interface Step {
    id: string;
    title: string;
    description: string;
    done: boolean;
    action_label: string | null;
    url: string | null;
  }

  interface Onboarding {
    steps: Step[];
    complete: boolean;
  }

  let onboarding: Onboarding | null = null;
  let collapsed = true;
  let installing = "";
  let busy = "";
  let stepError = "";

  // 未完成时的「怎么开启」快捷入口
  const guidance: Record<
    string,
    { label: string; action: "obs" | "sound" | "wifi" }
  > = {
    obs: { label: "打开 OBS", action: "obs" },
    vbcable: { label: "声音设置", action: "sound" },
    same_wifi: { label: "Wi-Fi 设置", action: "wifi" },
  };

  async function load() {
    try {
      onboarding = await invoke<Onboarding>("get_onboarding");
      collapsed = onboarding?.complete ?? true;
    } catch {
      /* 引导加载失败不影响主流程 */
    }
  }

  async function refresh() {
    await load();
    // 同时让设置页的「运行环境」也刷新
    recheckEnvironment();
  }

  onMount(() => {
    // 设计预览模式下用模拟数据，方便在没有 Tauri 的浏览器里查看
    const mock = (window as any).__LINKCAST_MOCK__;
    if (!(window as any).__TAURI_INTERNALS__ && mock?.onboarding) {
      onboarding = mock.onboarding;
      collapsed = false;
      return;
    }

    load();

    // 环境重检 / 手机上下线后刷新引导，避免步骤状态过期
    let unlisten: Array<UnlistenFn> = [];
    let disposed = false;
    Promise.all([
      listen("linkcast://environment-checked", () => load()),
      listen("linkcast://phones-updated", () => load()),
    ]).then((list) => {
      if (disposed) list.forEach((u) => u());
      else unlisten = list;
    });

    return () => {
      disposed = true;
      unlisten.forEach((u) => u());
    };
  });

  async function openStep(step: Step) {
    if (step.id === "obs" || step.id === "vbcable") {
      installing = step.id;
      stepError = "";
      try {
        const msg = await invoke<string>("install_environment", {
          target: step.id,
        });
        pushLog("info", msg);
        await recheckEnvironment();
        await load();
      } catch (e) {
        pushLog("error", `安装失败: ${e}`);
        stepError = String(e);
        await recheckEnvironment();
      } finally {
        installing = "";
      }
    } else if (step.url) {
      window.open(step.url, "_blank");
    }
  }

  async function runGuidance(action: "obs" | "sound" | "wifi") {
    busy = action;
    try {
      const msg = await invoke<string>("open_guidance", { target: action });
      pushLog("info", msg);
    } catch (e) {
      pushLog("error", String(e));
    } finally {
      busy = "";
    }
  }

  $: progress = onboarding
    ? onboarding.steps.filter((s) => s.done).length
    : 0;
  $: total = onboarding?.steps.length ?? 0;
</script>

{#if onboarding}
  <div class="card overflow-hidden">
    <div class="flex w-full items-center justify-between px-5 py-3.5">
      <button
        class="flex min-w-0 flex-1 items-center gap-2.5 text-left transition-colors hover:opacity-80"
        on:click={() => (collapsed = !collapsed)}
      >
        <div
          class="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg {onboarding.complete
            ? 'bg-ok/10 text-ok'
            : 'bg-brand-50 text-brand-600'}"
        >
          <Icon name={onboarding.complete ? "check" : "sparkles"} size={15} />
        </div>
        <div class="min-w-0">
          <div class="text-[13px] font-semibold text-ink-900">
            {onboarding.complete ? "全部就绪" : "开始使用前需要准备"}
          </div>
          <div class="mt-0.5 text-[10px] text-ink-400">
            {#if onboarding.complete}
              已完成 {total} 个步骤，随时可以连接手机
            {:else}
              已完成 {progress} / {total} 步
            {/if}
          </div>
        </div>
      </button>

      <div class="flex shrink-0 items-center gap-2">
        {#if !onboarding.complete}
          <div class="h-1.5 w-16 overflow-hidden rounded-full bg-ink-100">
            <div
              class="h-full rounded-full bg-brand-500 transition-all duration-500 ease-spring"
              style="width: {(progress / total) * 100}%"
            ></div>
          </div>
        {/if}
        <button
          class="flex h-6 w-6 items-center justify-center rounded-md text-ink-400 transition-colors hover:bg-ink-100 hover:text-ink-700"
          title="重新检测"
          aria-label="重新检测"
          on:click={refresh}
        >
          <Icon name="refresh" size={13} />
        </button>
        <button
          class="flex h-6 w-6 items-center justify-center rounded-md text-ink-300 transition-transform duration-200 hover:text-ink-600"
          class:-rotate-90={collapsed}
          title={collapsed ? "展开" : "收起"}
          aria-label="展开或收起"
          on:click={() => (collapsed = !collapsed)}
        >
          <Icon name="chevronDown" size={16} />
        </button>
      </div>
    </div>

    {#if !collapsed}
      <div class="space-y-3 border-t border-ink-100 px-5 py-4">
        {#each onboarding.steps as step, i (step.id)}
          <div class="flex items-start gap-3">
            <!-- 序号/完成标记 -->
            <div
              class="mt-0.5 flex h-5 w-5 shrink-0 items-center justify-center rounded-full text-[10px] font-semibold {step.done
                ? 'bg-ok text-white'
                : 'bg-ink-100 text-ink-500'}"
            >
              {#if step.done}
                <Icon name="check" size={12} />
              {:else}
                {i + 1}
              {/if}
            </div>

            <div class="min-w-0 flex-1">
              <div
                class="text-[12px] font-medium {step.done
                  ? 'text-ink-400 line-through'
                  : 'text-ink-800'}"
              >
                {step.title}
              </div>
              {#if !step.done}
                <div class="mt-0.5 text-[11px] leading-relaxed text-ink-400">
                  {step.description}
                </div>

                <!-- 怎么开启 / 在哪里设置 -->
                {#if guidance[step.id]}
                  <button
                    class="mt-1.5 inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10.5px] text-brand-600 transition-colors hover:bg-brand-50"
                    on:click={() => runGuidance(guidance[step.id].action)}
                    disabled={busy === guidance[step.id].action}
                  >
                    <Icon name="chevronRight" size={11} />
                    {busy === guidance[step.id].action
                      ? "打开中…"
                      : guidance[step.id].label}
                  </button>
                {/if}
              {/if}
            </div>

            {#if !step.done && step.action_label}
              <button
                class="btn-soft shrink-0 !px-2.5 !py-1 text-[11px]"
                on:click={() => openStep(step)}
                disabled={installing === step.id}
              >
                <Icon name="download" size={11} />
                {installing === step.id ? "安装中…" : step.action_label}
              </button>
            {/if}
          </div>
        {/each}

        {#if stepError}
          <div class="rounded-xl border border-danger/20 bg-danger/5 px-3 py-2.5 text-[11px] leading-relaxed text-ink-700">
            <div class="flex items-start gap-2">
              <span class="mt-0.5 shrink-0 text-danger"><Icon name="warning" size={13} /></span>
              <p class="min-w-0 flex-1 selectable break-words">{stepError}</p>
              <button
                class="shrink-0 text-ink-400 transition-colors hover:text-ink-600"
                on:click={() => (stepError = "")}
                aria-label="关闭安装错误提示"
              >✕</button>
            </div>
          </div>
        {/if}
      </div>
    {/if}
  </div>
{/if}
