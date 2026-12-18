import type { Counts } from "./api";

const number = new Intl.NumberFormat("zh-CN");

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
