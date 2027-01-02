import { fileURLToPath } from "node:url";
import { defineConfig, normalizePath } from "vite";
import react from "@vitejs/plugin-react";

import { rivWasm } from "./scripts/build-riv-web.mjs";

const icon = normalizePath(fileURLToPath(new URL("../../assets/icon.svg", import.meta.url)));

export default defineConfig({
  plugins: [
    react(),
    {
      name: "airhand:dev-icon",
      apply: "serve",
      // Vite rewrites the out-of-root favicon at build time, but not in dev.
      transformIndexHtml: (html) => html.replace("../../assets/icon.svg", encodeURI(`/@fs/${icon}`)),
    },
  ],
  // 相对路径：网页版放在反向代理的子路径下（例如 https://example.com/airhand/）也能用
  base: "./",
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    // 只开放共用图标和已验证的解码器，不开放整个构建缓存。
    fs: { strict: true, allow: [".", icon, normalizePath(rivWasm)] },
    // 在浏览器里打开开发服务器 = 网页版：WebSocket 转给本机运行的 airhand-web（见 README"开发"一节）
    proxy: { "/ws": { target: "http://127.0.0.1:8080", ws: true } },
  },
  build: {
    target: "es2023",
    assetsInlineLimit: 0,
    chunkSizeWarningLimit: 800,
  },
  worker: {
    format: "es",
    // libopus-wasm 只在 Node 环境才动态导入它，浏览器的 Worker 不需要打包占位模块。
    rolldownOptions: { external: ["node:module"] },
  },
});
