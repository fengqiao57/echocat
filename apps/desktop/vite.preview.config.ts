import { defineConfig } from "vite";
import { svelte, vitePreprocess } from "@sveltejs/vite-plugin-svelte";
import path from "node:path";

// 设计预览专用构建：入口是 preview.html，用 mock 数据渲染完整界面。
// 仅供视觉走查，不进入发布产物。
export default defineConfig({
  plugins: [svelte({ preprocess: vitePreprocess() })],
  resolve: {
    alias: { $lib: path.resolve("./src/lib") },
  },
  base: "./",
  build: {
    outDir: "dist-preview",
    emptyOutDir: true,
    target: "esnext",
    rollupOptions: {
      input: path.resolve("./preview.html"),
    },
  },
});
