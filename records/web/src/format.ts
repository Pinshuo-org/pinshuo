import type { Counts } from "./api";

let number = new Intl.NumberFormat("en-US");

/** Set by the language provider (an Intl tag such as `zh-CN`), so counts follow the page language. */
export function setFormatLocale(tag: string): void {
  number = new Intl.NumberFormat(tag);
}

export const formatCount = (n: number): string => number.format(n);

/** Writes a ratio as a percentage; returns "—" when the denominator is 0, since it means nothing. */
export function formatRate(part: number, whole: number): string {
  return whole > 0 ? `${((part / whole) * 100).toFixed(1)}%` : "—";
}

/** Writes milliseconds as seconds with one decimal place; returns "—" when there are no samples. */
export function formatSeconds(totalMs: number, samples: number): string {
  return samples > 0 ? `${(totalMs / samples / 1000).toFixed(1)} s` : "—";
}

/** `2026-12-17` → `12-17`, used for chart ticks. */
export const shortDate = (date: string): string => date.slice(5);

/** Unix milliseconds → local time as `YYYY-MM-DD HH:mm`. */
export function formatTime(ms: number): string {
  const d = new Date(ms);
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/** Whether this day has any records (including undone ones). */
export function isActive(c: Counts): boolean {
  return c.pinyin.decisions + c.pinyin.undone + c.speech.decisions > 0;
}

/** "3 minutes ago", in the page language (an Intl tag such as `zh-CN`). Under a minute reads as "now"; the largest unit is days. */
export function formatAgo(ms: number, now: number, tag: string): string {
  const rtf = new Intl.RelativeTimeFormat(tag, { numeric: "auto" });
  const seconds = Math.round((ms - now) / 1000);
  const abs = Math.abs(seconds);
  if (abs < 60) return rtf.format(0, "second");
  if (abs < 3600) return rtf.format(Math.round(seconds / 60), "minute");
  if (abs < 86_400) return rtf.format(Math.round(seconds / 3600), "hour");
  return rtf.format(Math.round(seconds / 86_400), "day");
}
