/// <reference types="vitest/config" />
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import path from "node:path";
import { defineConfig } from "vite";

// In development, forward /api to the locally running pinshuo-records (listens on 127.0.0.1:8787 by default).
export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: { alias: { "@": path.resolve(__dirname, "src") } },
  server: { proxy: { "/api": "http://127.0.0.1:8787" } },
  test: { environment: "jsdom", globals: false, setupFiles: ["./src/test-setup.ts"] },
});
