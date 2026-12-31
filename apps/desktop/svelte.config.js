import { vitePreprocess } from "@sveltejs/vite-plugin-svelte";

/** @type {import('@sveltejs/vite-plugin-svelte').SvelteConfig} */
export default {
  // vitePreprocess 是 Svelte 官方的 TS 预处理器，
  // 由 vite 插件内置，行为与构建管线一致。
  // 之前用 svelte-preprocess 自定义配置会把 import 剥掉，
  // 导致模板里所有组件与 store 都「未定义」——表现为白屏。
  preprocess: vitePreprocess(),
};
