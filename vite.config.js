import { defineConfig } from "vite";
import { sveltekit } from "@sveltejs/kit/vite";
// SvelteKit 3 moved configuration into the vite plugin; svelte.config.js is
// no longer read (removed — see commit message). adapter-static with an SPA
// fallback is what Tauri needs: no SSR, index.html fallback for client routes.
import adapter from "@sveltejs/adapter-static";
import process from "node:process";
const host = process.env.TAURI_DEV_HOST;

// https://vite.dev/config/
export default defineConfig(() => ({
  plugins: [
    sveltekit({
      adapter: adapter({ fallback: "index.html" }),
    }),
  ],

  // Vite options tailored for Tauri development and only applied in `tauri dev` or `tauri build`
  //
  // 1. prevent Vite from obscuring rust errors
  clearScreen: false,
  // 2. tauri expects a fixed port, fail if that port is not available.
  // 1420 is the Tauri template default and another local app (Ogmara
  // Desktop) owns it — a webview that resolves localhost into the other
  // server loads the wrong UI, so this app stays on its own port.
  server: {
    port: 1424,
    strictPort: true,
    host: host || "127.0.0.1",
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 1425,
        }
      : undefined,
    watch: {
      // 3. tell Vite to ignore watching `src-tauri`
      ignored: ["**/src-tauri/**"],
    },
  },
}));
