/**
 * The candidate card's colours: the built-in themes are the product's own files, and the other roles are derived from
 * surface, text and accent the way frontends/ui/src/theme.rs does it (without its contrast correction, which the
 * built-in colours do not need).
 */
import amber from "../../crates/pinshuo-config/themes/amber.json";
import dai from "../../crates/pinshuo-config/themes/dai.json";
import indigo from "../../crates/pinshuo-config/themes/indigo.json";
import moss from "../../crates/pinshuo-config/themes/moss.json";
import rouge from "../../crates/pinshuo-config/themes/rouge.json";

interface Variant {
  surface: string;
  text: string;
  accent: string;
}

/** `system` without a desktop to follow: Breeze, the product's own fallback. */
const breeze = { name: "跟随系统", dark: { surface: "#2d3033", text: "#fcfcfc", accent: "#3daee9" }, light: { surface: "#fbfbfb", text: "#232627", accent: "#3daee9" } };

export const THEMES: Record<string, { name: string; dark: Variant; light: Variant }> = { system: breeze, dai, indigo, amber, rouge, moss };

const channels = (hex: string) => [1, 3, 5].map((at) => parseInt(hex.slice(at, at + 2), 16));

const mix = (a: string, b: string, share: number) => {
  const other = channels(b);
  return `#${channels(a)
    .map((value, i) => Math.round(value * (1 - share) + other[i]! * share).toString(16).padStart(2, "0"))
    .join("")}`;
};

const luminance = (hex: string) => {
  const [r, g, b] = channels(hex).map((v) => (v / 255 <= 0.04045 ? v / 255 / 12.92 : ((v / 255 + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r! + 0.7152 * g! + 0.0722 * b!;
};

/** The CSS custom properties of the card and the toolbar. */
export function cardColors(theme: string, dark: boolean): Record<string, string> {
  const found = THEMES[theme] ?? breeze;
  const { surface, text, accent } = dark ? found.dark : found.light;
  const contrast = (other: string) => (Math.max(luminance(accent), luminance(other)) + 0.05) / (Math.min(luminance(accent), luminance(other)) + 0.05);
  return {
    "--card-surface": surface,
    "--card-text": text,
    "--card-mute": mix(text, surface, 0.4),
    "--card-accent": accent,
    "--card-on-accent": contrast("#ffffff") >= contrast("#101214") ? "#ffffff" : "#101214",
    "--card-hl": mix(surface, accent, dark ? 0.24 : 0.17),
  };
}
