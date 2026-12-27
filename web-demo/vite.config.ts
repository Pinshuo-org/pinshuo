/// <reference types="vitest/config" />
/**
 * The web demo: two static pages. `index.html` is the typing and voice playground; `records/index.html` is the records
 * center, built from the unchanged sources in `records/web` with a fake API (src/records/mock.ts).
 * `base: "./"` keeps every address relative, so the build works at a domain root and under a GitHub Pages project path.
 */
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import path from "node:path";
import { defineConfig } from "vite";

const here = import.meta.dirname;
const records = path.resolve(here, "../records/web/src");

export default defineConfig({
  base: "./",
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: {
      "records-app": path.join(records, "App.tsx"),
      "@": records,
      // records/web has its own node_modules: without these both pages would load two copies of React and of the
      // libraries built on it.
      ...Object.fromEntries(["react", "react-dom", "radix-ui", "lucide-react"].map((name) => [name, path.resolve(here, "node_modules", name)])),
    },
  },
  server: { fs: { allow: [path.resolve(here, "..")] } },
  build: {
    rollupOptions: { input: { main: path.resolve(here, "index.html"), records: path.resolve(here, "records/index.html") } },
  },
  test: {
    environment: "jsdom",
    include: ["tests/**/*.test.{ts,tsx}"],
  },
});
