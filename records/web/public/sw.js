// Service worker of the Pinshuo records center: caches only the page shell, so it can be installed as a PWA and still open offline.
// - /api/ always goes to the network and is not cached: statistics are computed on request, and stale numbers are worse than an error.
// - Page navigation: network first; on success the cached index.html is updated. Offline it uses the cached shell (the page then says no data can be read).
// - File names under /assets/ carry a content hash and never change: cache first.
// When the caching strategy here changes, bump the CACHE version; old caches are cleared on activate.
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
