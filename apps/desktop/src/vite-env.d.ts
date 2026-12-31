/// <reference types="svelte" />
/// <reference types="vite/client" />
/// <reference types="node" />

declare module "*.svelte" {
  import type { ComponentConstructorOptions, ComponentType, SvelteComponent } from "svelte";

  const component: ComponentType<SvelteComponent>;
  export default component;
}
