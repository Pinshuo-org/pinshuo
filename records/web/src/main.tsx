import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import "./ui.css";
import "./styles.css";

const root = document.getElementById("root");
if (!root) throw new Error("index.html 里没有 #root");
createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);

// 装成 PWA 要有 service worker。只在生产构建里注册:开发服务器(pnpm dev)上缓存会挡住热更新。
if (import.meta.env.PROD && "serviceWorker" in navigator) {
  window.addEventListener("load", () => {
    navigator.serviceWorker.register("/sw.js").catch((error: unknown) => {
      console.warn("service worker 注册失败,页面照常用,只是不能离线打开:", error);
    });
  });
}
