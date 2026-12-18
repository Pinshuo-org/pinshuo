/// <reference types="vitest/config" />
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import path from "node:path";
import { defineConfig } from "vite";

// 开发时把 /api 转给本机跑着的 pinshuo-records(默认监听 127.0.0.1:8787)。
export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: { alias: { "@": path.resolve(__dirname, "src") } },
  server: { proxy: { "/api": "http://127.0.0.1:8787" } },
  test: { environment: "jsdom", globals: false, setupFiles: ["./src/test-setup.ts"] },
});
