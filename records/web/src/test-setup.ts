// jsdom has no matchMedia or ResizeObserver; shadcn's Sidebar (useIsMobile) and Radix need them.
if (typeof window !== "undefined") {
  if (!window.matchMedia) {
    window.matchMedia = (query: string) =>
      ({
        matches: false,
        media: query,
        onchange: null,
        addEventListener: () => {},
        removeEventListener: () => {},
        addListener: () => {},
        removeListener: () => {},
        dispatchEvent: () => false,
      }) as MediaQueryList;
  }
  if (!("ResizeObserver" in window)) {
    (window as unknown as { ResizeObserver: unknown }).ResizeObserver = class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
  }
  window.scrollTo = () => {};
  // Newer Node versions ship an experimental `localStorage` that shadows jsdom's and is unusable without a file; use a plain in-memory one.
  let usable = false;
  try {
    usable = typeof globalThis.localStorage?.getItem === "function";
  } catch {
    usable = false;
  }
  if (!usable) {
    const data = new Map<string, string>();
    const memory: Storage = {
      get length() {
        return data.size;
      },
      clear: () => data.clear(),
      getItem: (key) => data.get(key) ?? null,
      key: (index) => [...data.keys()][index] ?? null,
      removeItem: (key) => void data.delete(key),
      setItem: (key, value) => void data.set(key, String(value)),
    };
    for (const target of [window, globalThis]) Object.defineProperty(target, "localStorage", { value: memory, configurable: true });
  }
}
