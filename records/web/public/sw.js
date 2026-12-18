// 拼说记录中心的 service worker:只缓存页面外壳,让它能装成 PWA、断网时还能打开。
// - /api/ 一律走网络,不缓存:统计是现算的,过期的数字比报错更糟。
// - 页面导航:网络优先,成功就更新缓存的 index.html;断网时用缓存的外壳(页面里会提示读不到数据)。
// - /assets/ 下的文件名带内容哈希,内容不会变:缓存优先。
// 改了这里的缓存策略,把 CACHE 的版本号加一,旧缓存会在 activate 时清掉。
const CACHE = "pinshuo-records-shell-v1";
const SHELL = "/";

self.addEventListener("install", () => {
  self.skipWaiting();
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    (async () => {
      for (const key of await caches.keys()) {
        if (key !== CACHE) await caches.delete(key);
      }
      await self.clients.claim();
    })(),
  );
});

self.addEventListener("fetch", (event) => {
  const request = event.request;
  if (request.method !== "GET") return;
  const url = new URL(request.url);
  if (url.origin !== self.location.origin || url.pathname.startsWith("/api/")) return;

  if (request.mode === "navigate") {
    event.respondWith(
      (async () => {
        try {
          const response = await fetch(request);
          if (response.ok) (await caches.open(CACHE)).put(SHELL, response.clone());
          return response;
        } catch {
          return (await caches.match(SHELL)) ?? Response.error();
        }
      })(),
    );
    return;
  }

  if (url.pathname.startsWith("/assets/")) {
    event.respondWith(
      (async () => {
        const cached = await caches.match(request);
        if (cached) return cached;
        const response = await fetch(request);
        if (response.ok) (await caches.open(CACHE)).put(request, response.clone());
        return response;
      })(),
    );
  }
});
