import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";

const pub = join(__dirname, "..", "public");
const manifest = JSON.parse(readFileSync(join(pub, "manifest.webmanifest"), "utf8")) as {
  start_url: string;
  scope: string;
  display: string;
  name: string;
  icons: { src: string; sizes: string; purpose?: string }[];
};

describe("PWA manifest", () => {
  it("is installable: standalone, rooted, with 192 and 512 icons and a maskable one", () => {
    expect(manifest.display).toBe("standalone");
    expect(manifest.start_url).toBe("/");
    expect(manifest.scope).toBe("/");
    expect(manifest.name.length).toBeGreaterThan(0);
    const sizes = manifest.icons.map((i) => i.sizes);
    expect(sizes).toContain("192x192");
    expect(sizes).toContain("512x512");
    expect(manifest.icons.some((i) => i.purpose === "maskable")).toBe(true);
  });

  it("only points at files that exist in public/", () => {
    for (const icon of manifest.icons) expect(existsSync(join(pub, icon.src)), icon.src).toBe(true);
  });

  it("ships a service worker that leaves the API to the network", () => {
    const sw = readFileSync(join(pub, "sw.js"), "utf8");
    expect(sw).toContain('startsWith("/api/")');
  });

  it("sets the theme from an external script, because the server's Content-Security-Policy blocks inline ones", () => {
    const html = readFileSync(join(__dirname, "..", "index.html"), "utf8");
    expect(html).toContain('<script src="/theme-init.js"></script>');
    expect(html).not.toMatch(/<script(?![^>]*\ssrc=)[^>]*>/); // no inline script
    const script = readFileSync(join(pub, "theme-init.js"), "utf8");
    expect(script).toContain("pinshuo-records.theme");
  });

  it("is linked from index.html", () => {
    const html = readFileSync(join(__dirname, "..", "index.html"), "utf8");
    expect(html).toContain('rel="manifest" href="/manifest.webmanifest"');
  });
});
